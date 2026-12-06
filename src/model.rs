use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct DriveInfo {
    pub letter: char,
    pub root: PathBuf,
    pub label: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub is_system_drive: bool,
}

impl DriveInfo {
    pub fn display_name(&self) -> String {
        let tag = if self.is_system_drive {
            "System"
        } else if !self.label.is_empty() {
            self.label.as_str()
        } else {
            "Local Disk"
        };
        format!("{}:\\ ({})", self.letter, tag)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    SafeToRemove,
    MoveToDrive,
    ReviewCarefully,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::SafeToRemove => "Safe to Remove",
            Category::MoveToDrive => "Move to Another Drive",
            Category::ReviewCarefully => "Review Carefully",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupAction {
    /// Remove all files and subdirectories inside `path`, keeping `path` itself.
    ClearFolderContents,
    /// Remove `path` directory entirely.
    DeleteDirectory,
    /// Delete files inside a folder whose lowercase filename starts with `prefix` and ends with `suffix`.
    DeleteMatchingFiles {
        prefix: String,
        suffix: String,
    },
    /// Delete a single file at `path`.
    DeleteSingleFile,
    /// Empty the Recycle Bin on the target drive via PowerShell `Clear-RecycleBin`.
    EmptyRecycleBin {
        drive_letter: char,
    },
    /// Move a folder or file to another drive using `robocopy /MOVE`.
    MoveToOtherDrive {
        is_dir: bool,
    },
    /// Protected Windows OS item; never deleted by batch script.
    ProtectedSystemNote {
        guidance: String,
    },
}

#[derive(Debug, Clone)]
pub struct FindingItem {
    pub id: String,
    pub category: Category,
    pub title: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub file_count: u64,
    pub reason: String,
    pub action: CleanupAction,
    pub requires_admin: bool,
    pub recommended: bool,
    pub selectable: bool,
    pub selected: bool,
}

#[derive(Debug, Clone)]
pub struct FolderSummary {
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub drive: DriveInfo,
    pub duration_secs: f64,
    pub total_files_scanned: u64,
    pub total_dirs_scanned: u64,
    pub total_bytes_scanned: u64,
    pub skipped_access_denied: u64,
    pub skipped_reparse_points: u64,
    pub cancelled: bool,
    pub top_level_folders: Vec<FolderSummary>,
    pub items: Vec<FindingItem>,
}

impl ScanReport {
    pub fn total_reclaimable_safe(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.category == Category::SafeToRemove)
            .map(|i| i.size_bytes)
            .sum()
    }

    pub fn total_movable(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.category == Category::MoveToDrive)
            .map(|i| i.size_bytes)
            .sum()
    }

    pub fn selected_delete_bytes(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| {
                i.selected
                    && !matches!(
                        i.action,
                        CleanupAction::MoveToOtherDrive { .. }
                            | CleanupAction::ProtectedSystemNote { .. }
                    )
            })
            .map(|i| i.size_bytes)
            .sum()
    }

    pub fn selected_move_bytes(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.selected && matches!(i.action, CleanupAction::MoveToOtherDrive { .. }))
            .map(|i| i.size_bytes)
            .sum()
    }

    pub fn selected_count(&self) -> usize {
        self.items.iter().filter(|i| i.selected).count()
    }

    pub fn any_selected_requires_admin(&self) -> bool {
        self.items.iter().any(|i| i.selected && i.requires_admin)
    }
}

#[derive(Debug)]
pub struct ScanProgress {
    pub files_scanned: AtomicU64,
    pub dirs_scanned: AtomicU64,
    pub bytes_scanned: AtomicU64,
    pub access_denied: AtomicU64,
    pub cancel_requested: AtomicBool,
    pub current_path: Mutex<String>,
}

impl ScanProgress {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            files_scanned: AtomicU64::new(0),
            dirs_scanned: AtomicU64::new(0),
            bytes_scanned: AtomicU64::new(0),
            access_denied: AtomicU64::new(0),
            cancel_requested: AtomicBool::new(false),
            current_path: Mutex::new(String::new()),
        })
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    const GB: f64 = 1024.0 * MB;
    const TB: f64 = 1024.0 * GB;

    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}
