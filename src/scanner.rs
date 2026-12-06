use crate::drives::{is_protected_path, normalize_win_path};
use crate::model::{
    Category, CleanupAction, DriveInfo, FindingItem, FolderSummary, ScanProgress, ScanReport,
};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const MIN_SAFE_ITEM_BYTES: u64 = 1024; // 1 KB
const LARGE_FOLDER_THRESHOLD: u64 = 250 * 1024 * 1024; // 250 MB
const LARGE_FILE_THRESHOLD: u64 = 200 * 1024 * 1024; // 200 MB
const NOTABLE_EXT_FILE_THRESHOLD: u64 = 40 * 1024 * 1024; // 40 MB for installers/dumps/archives/ISOs

#[derive(Debug, Clone)]
struct RuleTemplate {
    norm_path: String,
    path: PathBuf,
    category: Category,
    title: String,
    reason: String,
    action: CleanupAction,
    requires_admin: bool,
    recommended: bool,
    selectable: bool,
}

#[derive(Debug, Clone)]
struct DirStat {
    path: PathBuf,
    size_bytes: u64,
    file_count: u64,
}

#[derive(Debug, Clone)]
struct FileCandidate {
    path: PathBuf,
    size_bytes: u64,
}

struct WalkCollector {
    rule_targets: HashSet<String>,
    matched_rules: Mutex<HashMap<String, DirStat>>,
    top_level: Mutex<Vec<FolderSummary>>,
    large_folders: Mutex<Vec<DirStat>>,
    large_files: Mutex<Vec<FileCandidate>>,
    skipped_reparse: AtomicU64,
}

pub fn scan_drive(drive: DriveInfo, progress: Arc<ScanProgress>) -> ScanReport {
    let start = Instant::now();
    let templates = build_rule_templates(&drive);
    let rule_targets: HashSet<String> = templates.iter().map(|t| t.norm_path.clone()).collect();

    let collector = WalkCollector {
        rule_targets,
        matched_rules: Mutex::new(HashMap::new()),
        top_level: Mutex::new(Vec::new()),
        large_folders: Mutex::new(Vec::new()),
        large_files: Mutex::new(Vec::new()),
        skipped_reparse: AtomicU64::new(0),
    };

    let (total_bytes_scanned, total_files_scanned, total_dirs_scanned) =
        walk_dir(&drive.root, 0, &collector, &progress);

    let cancelled = progress.cancel_requested.load(Ordering::Relaxed);

    let mut top_level_folders = collector
        .top_level
        .into_inner()
        .unwrap_or_default();
    top_level_folders.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

    let matched_rules = collector.matched_rules.into_inner().unwrap_or_default();
    let mut large_folders = collector.large_folders.into_inner().unwrap_or_default();
    let mut large_files = collector.large_files.into_inner().unwrap_or_default();

    large_folders.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    large_files.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

    let items = build_findings(
        &drive,
        templates,
        matched_rules,
        large_folders,
        large_files,
    );

    ScanReport {
        drive,
        duration_secs: start.elapsed().as_secs_f64(),
        total_files_scanned,
        total_dirs_scanned,
        total_bytes_scanned,
        skipped_access_denied: progress.access_denied.load(Ordering::Relaxed),
        skipped_reparse_points: collector.skipped_reparse.load(Ordering::Relaxed),
        cancelled,
        top_level_folders,
        items,
    }
}

fn walk_dir(
    dir: &Path,
    depth: usize,
    collector: &WalkCollector,
    progress: &ScanProgress,
) -> (u64, u64, u64) {
    if progress.cancel_requested.load(Ordering::Relaxed) {
        return (0, 0, 0);
    }

    if depth <= 2 {
        if let Ok(mut cur) = progress.current_path.lock() {
            *cur = dir.to_string_lossy().into_owned();
        }
    }

    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => {
            progress.access_denied.fetch_add(1, Ordering::Relaxed);
            return (0, 0, 0);
        }
    };

    let mut local_bytes: u64 = 0;
    let mut local_files: u64 = 0;
    let mut local_dirs: u64 = 0;
    let mut subdirs: Vec<PathBuf> = Vec::new();

    for entry_res in entries {
        if progress.cancel_requested.load(Ordering::Relaxed) {
            break;
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => {
                progress.access_denied.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                progress.access_denied.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        let attrs = meta.file_attributes();
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            collector.skipped_reparse.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        if meta.is_dir() {
            local_dirs += 1;
            subdirs.push(path);
        } else {
            let size = meta.len();
            local_bytes += size;
            local_files += 1;

            if is_notable_file(&path, size) {
                if let Ok(mut lf) = collector.large_files.lock() {
                    lf.push(FileCandidate { path, size_bytes: size });
                }
            }
        }
    }

    progress.files_scanned.fetch_add(local_files, Ordering::Relaxed);
    progress.dirs_scanned.fetch_add(local_dirs, Ordering::Relaxed);
    progress.bytes_scanned.fetch_add(local_bytes, Ordering::Relaxed);

    let (sub_bytes, sub_files, sub_dirs) = if depth <= 4 && subdirs.len() > 1 {
        subdirs
            .into_par_iter()
            .map(|sub| walk_dir(&sub, depth + 1, collector, progress))
            .reduce(|| (0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2))
    } else {
        let mut acc = (0u64, 0u64, 0u64);
        for sub in subdirs {
            let r = walk_dir(&sub, depth + 1, collector, progress);
            acc.0 += r.0;
            acc.1 += r.1;
            acc.2 += r.2;
        }
        acc
    };

    let (total_bytes, total_files, total_dirs) = (
        local_bytes + sub_bytes,
        local_files + sub_files,
        local_dirs + sub_dirs,
    );

    if depth == 1 && total_bytes > 0 {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.to_string_lossy().into_owned());
        if let Ok(mut tl) = collector.top_level.lock() {
            tl.push(FolderSummary {
                name,
                path: dir.to_path_buf(),
                size_bytes: total_bytes,
                file_count: total_files,
            });
        }
    }

    if depth >= 1 {
        let norm = normalize_win_path(dir);
        if collector.rule_targets.contains(&norm) {
            if let Ok(mut mr) = collector.matched_rules.lock() {
                mr.insert(
                    norm,
                    DirStat {
                        path: dir.to_path_buf(),
                        size_bytes: total_bytes,
                        file_count: total_files,
                    },
                );
            }
        } else if depth <= 6 && total_bytes >= LARGE_FOLDER_THRESHOLD {
            if let Ok(mut lf) = collector.large_folders.lock() {
                lf.push(DirStat {
                    path: dir.to_path_buf(),
                    size_bytes: total_bytes,
                    file_count: total_files,
                });
            }
        }
    }

    (total_bytes, total_files, total_dirs)
}

fn is_notable_file(path: &Path, size: u64) -> bool {
    if size >= LARGE_FILE_THRESHOLD {
        return true;
    }
    if size < NOTABLE_EXT_FILE_THRESHOLD {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "dmp"
            | "log"
            | "tmp"
            | "bak"
            | "old"
            | "etl"
            | "iso"
            | "img"
            | "vhdx"
            | "vmdk"
            | "vdi"
            | "ova"
            | "msi"
            | "exe"
            | "zip"
            | "7z"
            | "rar"
            | "tar"
            | "gz"
            | "mp4"
            | "mkv"
            | "mov"
    )
}

fn build_rule_templates(drive: &DriveInfo) -> Vec<RuleTemplate> {
    let mut rules = Vec::new();
    let root = &drive.root;

    let mut add_rule = |path: PathBuf,
                        category: Category,
                        title: &str,
                        reason: &str,
                        action: CleanupAction,
                        requires_admin: bool,
                        recommended: bool,
                        selectable: bool| {
        if !path.exists() {
            return;
        }
        let norm_path = normalize_win_path(&path);
        if rules.iter().any(|r: &RuleTemplate| r.norm_path == norm_path) {
            return;
        }
        rules.push(RuleTemplate {
            norm_path,
            path,
            category,
            title: title.to_string(),
            reason: reason.to_string(),
            action,
            requires_admin,
            recommended,
            selectable,
        });
    };

    // Drive-level Recycle Bin
    add_rule(
        root.join("$Recycle.Bin"),
        Category::SafeToRemove,
        &format!("Recycle Bin ({}:)", drive.letter),
        "Deleted files still waiting in the Recycle Bin on this drive.",
        CleanupAction::EmptyRecycleBin {
            drive_letter: drive.letter,
        },
        false,
        true,
        true,
    );

    if drive.is_system_drive {
        // Windows system temp & caches (includes AutoCleaner.bat targets + expert Windows rules)
        add_rule(
            root.join("Windows").join("Temp"),
            Category::SafeToRemove,
            "Windows System Temp",
            "Temporary files created by Windows services and installers. Safe to clear contents.",
            CleanupAction::ClearFolderContents,
            true,
            true,
            true,
        );
        add_rule(
            root.join("Windows").join("Prefetch"),
            Category::SafeToRemove,
            "Windows Prefetch Cache",
            "App launch trace caches. Safe to clear; Windows rebuilds active entries automatically.",
            CleanupAction::ClearFolderContents,
            true,
            false,
            true,
        );
        add_rule(
            root.join("Windows").join("SoftwareDistribution").join("Download"),
            Category::SafeToRemove,
            "Windows Update Download Cache",
            "Cached Windows Update installer payloads already processed by Windows Update.",
            CleanupAction::ClearFolderContents,
            true,
            true,
            true,
        );
        add_rule(
            root.join("Windows")
                .join("ServiceProfiles")
                .join("NetworkService")
                .join("AppData")
                .join("Local")
                .join("Microsoft")
                .join("Windows")
                .join("DeliveryOptimization")
                .join("Cache"),
            Category::SafeToRemove,
            "Delivery Optimization Cache",
            "Peer-to-peer Windows Update and Store download cache.",
            CleanupAction::ClearFolderContents,
            true,
            true,
            true,
        );
        add_rule(
            root.join("Windows").join("Minidump"),
            Category::SafeToRemove,
            "Windows Kernel Minidumps",
            "Old BSOD crash minidump files. Safe to remove unless actively debugging crashes.",
            CleanupAction::ClearFolderContents,
            true,
            true,
            true,
        );
        add_rule(
            root.join("Windows").join("Logs").join("CBS"),
            Category::SafeToRemove,
            "Windows CBS Servicing Logs",
            "Component-Based Servicing diagnostic logs that grow large over time.",
            CleanupAction::ClearFolderContents,
            true,
            true,
            true,
        );
        add_rule(
            root.join("Windows").join("Panther"),
            Category::SafeToRemove,
            "Windows Setup Panther Logs",
            "Leftover Windows upgrade/setup log files.",
            CleanupAction::ClearFolderContents,
            true,
            false,
            true,
        );
        add_rule(
            root.join("ProgramData").join("Microsoft").join("Windows").join("WER"),
            Category::SafeToRemove,
            "System Error Reports (WER)",
            "Queued and archived Windows Error Reporting crash telemetry.",
            CleanupAction::ClearFolderContents,
            true,
            true,
            true,
        );
        add_rule(
            root.join("Windows.old"),
            Category::ReviewCarefully,
            "Previous Windows Installation (Windows.old)",
            "Allows rolling back to an older Windows version. Safe to remove if your current build is stable.",
            CleanupAction::DeleteDirectory,
            true,
            false,
            true,
        );
        add_rule(
            root.join("ProgramData").join("Package Cache"),
            Category::ReviewCarefully,
            "MSI / Visual Studio Package Cache",
            "Installer repair/uninstall cache. Removing it can break Repair/Uninstall for Visual Studio or SDKs.",
            CleanupAction::ClearFolderContents,
            true,
            false,
            true,
        );
        add_rule(
            root.join("Windows").join("WinSxS"),
            Category::ReviewCarefully,
            "Windows Component Store (WinSxS)",
            "Core OS component store. Do NOT delete manually; use 'DISM /Online /Cleanup-Image /StartComponentCleanup'.",
            CleanupAction::ProtectedSystemNote {
                guidance: "Run elevated: DISM /Online /Cleanup-Image /StartComponentCleanup".to_string(),
            },
            true,
            false,
            false,
        );
        add_rule(
            root.join("Windows").join("Installer"),
            Category::ReviewCarefully,
            "Windows Installer MSI Cache",
            "Stores MSI packages needed to update or uninstall apps. Do NOT delete manually.",
            CleanupAction::ProtectedSystemNote {
                guidance: "Managed by Windows Installer; uninstall unused programs via Settings instead.".to_string(),
            },
            true,
            false,
            false,
        );
    }

    // Only inspect the current Windows user's profile when it resides on this drive
    // so one user never sees or cleans another user's personal folders or caches.
    if let Some(user_path) = current_user_profile_on_drive(drive) {
        let uname = user_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "CurrentUser".to_string());
        let local = user_path.join("AppData").join("Local");
        let local_low = user_path.join("AppData").join("LocalLow");
        let roaming = user_path.join("AppData").join("Roaming");

        {

            add_rule(
                local.join("Temp"),
                Category::SafeToRemove,
                &format!("User Temp ({})", uname),
                "User %TEMP% folder containing temporary installer and app scratch files.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                roaming.join("Microsoft").join("Windows").join("Recent"),
                Category::SafeToRemove,
                &format!("Recent Items Shortcuts ({})", uname),
                "Quick-access shortcut (.lnk) history only; does not delete actual files.",
                CleanupAction::ClearFolderContents,
                false,
                false,
                true,
            );
            add_rule(
                local.join("CrashDumps"),
                Category::SafeToRemove,
                &format!("Application Crash Dumps ({})", uname),
                "User-mode crash dump (.dmp) files left by crashed apps.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("Microsoft").join("Windows").join("WER"),
                Category::SafeToRemove,
                &format!("User Error Reports ({})", uname),
                "User Windows Error Reporting archives and queues.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("Microsoft").join("Windows").join("INetCache"),
                Category::SafeToRemove,
                &format!("Windows INetCache ({})", uname),
                "Temporary internet cache used by Windows components.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("D3DSCache"),
                Category::SafeToRemove,
                &format!("Direct3D Shader Cache ({})", uname),
                "Compiled DirectX shader cache; safely regenerated when apps/games run.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("NVIDIA").join("DXCache"),
                Category::SafeToRemove,
                &format!("NVIDIA DirectX Shader Cache ({})", uname),
                "GPU shader cache; safely regenerated on demand.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("NVIDIA").join("GLCache"),
                Category::SafeToRemove,
                &format!("NVIDIA OpenGL Shader Cache ({})", uname),
                "GPU OpenGL shader cache; safely regenerated on demand.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("AMD").join("DxCache"),
                Category::SafeToRemove,
                &format!("AMD Shader Cache ({})", uname),
                "AMD GPU shader cache; safely regenerated on demand.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local_low.join("Intel").join("ShaderCache"),
                Category::SafeToRemove,
                &format!("Intel Shader Cache ({})", uname),
                "Intel GPU shader cache; safely regenerated on demand.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );

            // Browser caches (Cache/Code Cache/GPUCache only - preserves bookmarks, cookies, sessions)
            let browsers = [
                ("Google Chrome", local.join("Google").join("Chrome").join("User Data")),
                ("Microsoft Edge", local.join("Microsoft").join("Edge").join("User Data")),
                ("Brave Browser", local.join("BraveSoftware").join("Brave-Browser").join("User Data")),
            ];
            for (bname, bbase) in browsers {
                if bbase.exists() {
                    for profile in ["Default", "Profile 1", "Profile 2"] {
                        let prof_dir = bbase.join(profile);
                        if prof_dir.exists() {
                            add_rule(
                                prof_dir.join("Cache"),
                                Category::SafeToRemove,
                                &format!("{} Cache ({} / {})", bname, uname, profile),
                                "Web cache only. Bookmarks, logins, cookies, and history are untouched.",
                                CleanupAction::ClearFolderContents,
                                false,
                                true,
                                true,
                            );
                            add_rule(
                                prof_dir.join("Code Cache"),
                                Category::SafeToRemove,
                                &format!("{} JS Code Cache ({} / {})", bname, uname, profile),
                                "Compiled JS/WASM cache; automatically rebuilt as you browse.",
                                CleanupAction::ClearFolderContents,
                                false,
                                true,
                                true,
                            );
                        }
                    }
                }
            }

            // Firefox cache2
            let ff_profiles = local.join("Mozilla").join("Firefox").join("Profiles");
            if let Ok(ff_entries) = fs::read_dir(&ff_profiles) {
                for ff in ff_entries.flatten() {
                    let c2 = ff.path().join("cache2");
                    if c2.exists() {
                        add_rule(
                            c2,
                            Category::SafeToRemove,
                            &format!("Firefox Cache ({})", uname),
                            "Browser cache2 folder only; profiles, bookmarks, and logins remain intact.",
                            CleanupAction::ClearFolderContents,
                            false,
                            true,
                            true,
                        );
                    }
                }
            }

            // Developer tool caches (safe to purge, re-fetched on next build/install)
            add_rule(
                local.join("pip").join("cache"),
                Category::SafeToRemove,
                &format!("pip Package Cache ({})", uname),
                "Downloaded Python wheel/sdist cache. Safe to clear; does not affect installed packages.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("uv").join("cache"),
                Category::SafeToRemove,
                &format!("uv Package Cache ({})", uname),
                "Python uv download cache. Safe to clear; active virtualenvs stay intact.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("npm-cache"),
                Category::SafeToRemove,
                &format!("npm Cache ({})", uname),
                "npm package download cache. Does not touch project node_modules.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                roaming.join("npm-cache"),
                Category::SafeToRemove,
                &format!("npm Cache (Roaming / {})", uname),
                "npm package download cache. Does not touch project node_modules.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                local.join("NuGet").join("v3-cache"),
                Category::SafeToRemove,
                &format!("NuGet HTTP Cache ({})", uname),
                "NuGet v3 metadata cache.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
            add_rule(
                user_path.join(".cargo").join("registry").join("cache"),
                Category::ReviewCarefully,
                &format!("Cargo Registry Cache ({})", uname),
                "Cached Rust crate archives. Safe to clear if low on space, but crates will re-download on build.",
                CleanupAction::ClearFolderContents,
                false,
                false,
                true,
            );
            add_rule(
                user_path.join(".gradle").join("caches"),
                Category::ReviewCarefully,
                &format!("Gradle Build Caches ({})", uname),
                "Cached Java/Android build artifacts. Clearing forces Gradle to re-download dependencies.",
                CleanupAction::ClearFolderContents,
                false,
                false,
                true,
            );

            // User media / personal large folders -> Move to another drive on OS drive
            if drive.is_system_drive {
                add_rule(
                    user_path.join("Videos"),
                    Category::MoveToDrive,
                    &format!("User Videos ({})", uname),
                    "Personal video files consuming OS drive space; move to a secondary drive instead of deleting.",
                    CleanupAction::MoveToOtherDrive { is_dir: true },
                    false,
                    false,
                    true,
                );
                add_rule(
                    user_path.join("Music"),
                    Category::MoveToDrive,
                    &format!("User Music ({})", uname),
                    "Personal audio library; move to another drive rather than deleting.",
                    CleanupAction::MoveToOtherDrive { is_dir: true },
                    false,
                    false,
                    true,
                );
            }
        }
    }

    // Also include %TEMP% explicitly if it sits on this drive in a non-standard location
    if let Ok(temp_env) = std::env::var("TEMP") {
        let tp = PathBuf::from(&temp_env);
        if path_is_on_drive(&tp, drive.letter) {
            add_rule(
                tp,
                Category::SafeToRemove,
                "Active %TEMP% Directory",
                "Current user's %TEMP% directory.",
                CleanupAction::ClearFolderContents,
                false,
                true,
                true,
            );
        }
    }

    // Common large game libraries on system drive -> recommend moving to another drive
    if drive.is_system_drive {
        let game_dirs = [
            ("Riot Games", root.join("Riot Games")),
            ("XboxGames", root.join("XboxGames")),
            ("Medal Captures", root.join("Medal")),
            ("Steam Library", root.join("Program Files (x86)").join("Steam").join("steamapps").join("common")),
            ("Epic Games", root.join("Program Files").join("Epic Games")),
        ];
        for (title, gpath) in game_dirs {
            add_rule(
                gpath,
                Category::MoveToDrive,
                title,
                "Large game/media directory on the OS drive. Move to another drive (or relocate via launcher) instead of deleting.",
                CleanupAction::MoveToOtherDrive { is_dir: true },
                false,
                false,
                true,
            );
        }
    }

    rules
}

fn current_user_profile_on_drive(drive: &DriveInfo) -> Option<PathBuf> {
    let profile = std::env::var("USERPROFILE").ok()?;
    let p = PathBuf::from(profile);
    if path_is_on_drive(&p, drive.letter) && p.is_dir() {
        Some(p)
    } else {
        None
    }
}

fn is_foreign_user_profile_path(norm_path: &str, drive: &DriveInfo) -> bool {
    let users_prefix = format!("{}:\\users\\", drive.letter.to_ascii_lowercase());
    if !norm_path.starts_with(&users_prefix) {
        return false;
    }
    match current_user_profile_on_drive(drive) {
        Some(cur) => {
            let cur_norm = normalize_win_path(&cur);
            !(norm_path == cur_norm || norm_path.starts_with(&format!("{}\\", cur_norm)))
        }
        None => true,
    }
}

fn path_is_on_drive(path: &Path, drive_letter: char) -> bool {
    path.to_string_lossy()
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase() == drive_letter)
        .unwrap_or(false)
}

fn build_findings(
    drive: &DriveInfo,
    templates: Vec<RuleTemplate>,
    matched_rules: HashMap<String, DirStat>,
    large_folders: Vec<DirStat>,
    large_files: Vec<FileCandidate>,
) -> Vec<FindingItem> {
    let mut safe_items = Vec::new();
    let mut move_items = Vec::new();
    let mut review_items = Vec::new();

    let mut covered_norm_paths: Vec<String> = Vec::new();

    // 1. Convert matched expert rules into FindingItems
    for tmpl in templates {
        if let Some(stat) = matched_rules.get(&tmpl.norm_path) {
            // Thresholds: Safe >= 1 KB, Move >= 250 MB, Review >= 100 MB (or protected note >= 500 MB)
            let min_bytes = match tmpl.category {
                Category::SafeToRemove => MIN_SAFE_ITEM_BYTES,
                Category::MoveToDrive => 250 * 1024 * 1024,
                Category::ReviewCarefully => 100 * 1024 * 1024,
            };
            if stat.size_bytes < min_bytes {
                continue;
            }
            covered_norm_paths.push(tmpl.norm_path.clone());
            let item = FindingItem {
                id: String::new(),
                category: tmpl.category,
                title: tmpl.title,
                path: tmpl.path,
                size_bytes: stat.size_bytes,
                file_count: stat.file_count,
                reason: tmpl.reason,
                action: tmpl.action,
                requires_admin: tmpl.requires_admin,
                recommended: tmpl.recommended,
                selectable: tmpl.selectable,
                selected: false,
            };
            match item.category {
                Category::SafeToRemove => safe_items.push(item),
                Category::MoveToDrive => move_items.push(item),
                Category::ReviewCarefully => review_items.push(item),
            }
        }
    }

    // 2. Check Explorer thumbcache_*.db files for the current user only
    if let Some(user_path) = current_user_profile_on_drive(drive) {
        let explorer_dir = user_path
            .join("AppData")
            .join("Local")
            .join("Microsoft")
            .join("Windows")
            .join("Explorer");
        if let Ok(files) = fs::read_dir(&explorer_dir) {
            let mut total = 0u64;
            let mut count = 0u64;
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("thumbcache_") && name.ends_with(".db") {
                    if let Ok(m) = f.metadata() {
                        total += m.len();
                        count += 1;
                    }
                }
            }
            if total >= 5 * 1024 * 1024 {
                let uname = user_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "CurrentUser".to_string());
                safe_items.push(FindingItem {
                    id: String::new(),
                    category: Category::SafeToRemove,
                    title: format!("Thumbnail Cache ({})", uname),
                    path: explorer_dir,
                    size_bytes: total,
                    file_count: count,
                    reason: "Explorer thumbcache_*.db files; regenerated automatically when browsing folders. Active files locked by Explorer will be skipped safely.".to_string(),
                    action: CleanupAction::DeleteMatchingFiles {
                        prefix: "thumbcache_".to_string(),
                        suffix: ".db".to_string(),
                    },
                    requires_admin: false,
                    recommended: true,
                    selectable: true,
                    selected: false,
                });
            }
        }
    }

    // 3. Root system-managed files (hiberfil.sys, pagefile.sys, swapfile.sys, MEMORY.DMP)
    for (fname, title, reason, guidance) in [
        (
            "hiberfil.sys",
            "Windows Hibernation File (hiberfil.sys)",
            "Reserved by Windows for Hibernation and Fast Startup.",
            "Disable via elevated cmd if unused: powercfg /h off",
        ),
        (
            "pagefile.sys",
            "Windows Virtual Memory Pagefile (pagefile.sys)",
            "System virtual memory swap file. Do NOT delete manually.",
            "Adjust size in System Properties -> Performance -> Virtual Memory.",
        ),
        (
            "swapfile.sys",
            "Windows UWP Swap File (swapfile.sys)",
            "System memory swap file for modern/UWP apps. Do NOT delete manually.",
            "Managed automatically by Windows.",
        ),
    ] {
        let p = drive.root.join(fname);
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if meta.len() >= 100 * 1024 * 1024 {
                covered_norm_paths.push(normalize_win_path(&p));
                review_items.push(FindingItem {
                    id: String::new(),
                    category: Category::ReviewCarefully,
                    title: title.to_string(),
                    path: p,
                    size_bytes: meta.len(),
                    file_count: 1,
                    reason: reason.to_string(),
                    action: CleanupAction::ProtectedSystemNote {
                        guidance: guidance.to_string(),
                    },
                    requires_admin: true,
                    recommended: false,
                    selectable: false,
                    selected: false,
                });
            }
        }
    }

    let mem_dmp = drive.root.join("Windows").join("MEMORY.DMP");
    if let Ok(meta) = fs::symlink_metadata(&mem_dmp) {
        if meta.len() >= 1024 * 1024 {
            covered_norm_paths.push(normalize_win_path(&mem_dmp));
            safe_items.push(FindingItem {
                id: String::new(),
                category: Category::SafeToRemove,
                title: "Windows Full Memory Crash Dump (MEMORY.DMP)".to_string(),
                path: mem_dmp,
                size_bytes: meta.len(),
                file_count: 1,
                reason: "Large kernel crash dump created after a BSOD. Safe to delete unless debugging.".to_string(),
                action: CleanupAction::DeleteSingleFile,
                requires_admin: true,
                recommended: true,
                selectable: true,
                selected: false,
            });
        }
    }

    // 4. Notable large files discovered across the drive (avoiding duplicates inside covered paths)
    let mut seen_paths: HashSet<String> = covered_norm_paths.iter().cloned().collect();
    let mut extra_file_count = 0usize;
    for fc in large_files {
        if extra_file_count >= 35 {
            break;
        }
        let norm = normalize_win_path(&fc.path);
        if seen_paths.contains(&norm)
            || is_protected_path(&fc.path)
            || is_foreign_user_profile_path(&norm, drive)
        {
            continue;
        }
        if is_under_any(&norm, &covered_norm_paths) {
            continue;
        }
        // Skip core Windows binary files
        if norm.contains("\\windows\\system32\\")
            || norm.contains("\\windows\\syswow64\\")
            || norm.contains("\\windows\\winsxs\\")
        {
            continue;
        }

        let ext = fc
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let in_downloads = norm.contains("\\downloads\\");
        let name = fc
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| norm.clone());

        if matches!(ext.as_str(), "dmp" | "tmp" | "bak" | "old")
            || (ext == "log" && fc.size_bytes >= 50 * 1024 * 1024)
        {
            let needs_admin = norm.contains("\\windows\\") || norm.contains("\\programdata\\");
            seen_paths.insert(norm);
            extra_file_count += 1;
            safe_items.push(FindingItem {
                id: String::new(),
                category: Category::SafeToRemove,
                title: format!("Large Temp/Log/Dump File: {}", name),
                path: fc.path,
                size_bytes: fc.size_bytes,
                file_count: 1,
                reason: format!("Large .{} diagnostic/temporary file.", ext),
                action: CleanupAction::DeleteSingleFile,
                requires_admin: needs_admin,
                recommended: true,
                selectable: true,
                selected: false,
            });
        } else if in_downloads && matches!(ext.as_str(), "exe" | "msi") {
            seen_paths.insert(norm);
            extra_file_count += 1;
            safe_items.push(FindingItem {
                id: String::new(),
                category: Category::SafeToRemove,
                title: format!("Downloaded Installer: {}", name),
                path: fc.path,
                size_bytes: fc.size_bytes,
                file_count: 1,
                reason: "Installer executable in Downloads; safe to remove if the software is already installed.".to_string(),
                action: CleanupAction::DeleteSingleFile,
                requires_admin: false,
                recommended: false,
                selectable: true,
                selected: false,
            });
        } else if matches!(ext.as_str(), "iso" | "img" | "zip" | "7z" | "rar" | "mp4" | "mkv" | "mov" | "ova")
            && drive.is_system_drive
        {
            seen_paths.insert(norm);
            extra_file_count += 1;
            move_items.push(FindingItem {
                id: String::new(),
                category: Category::MoveToDrive,
                title: format!("Large Archive / Media / ISO: {}", name),
                path: fc.path,
                size_bytes: fc.size_bytes,
                file_count: 1,
                reason: "Large standalone archive, disk image, or media file on OS drive; move to another drive instead of deleting.".to_string(),
                action: CleanupAction::MoveToOtherDrive { is_dir: false },
                requires_admin: false,
                recommended: false,
                selectable: true,
                selected: false,
            });
        } else if fc.size_bytes >= LARGE_FILE_THRESHOLD {
            seen_paths.insert(norm.clone());
            extra_file_count += 1;
            let is_vm_disk = matches!(ext.as_str(), "vhdx" | "vmdk" | "vdi");
            let reason = if is_vm_disk {
                "Virtual machine / WSL / Docker disk image. Export or compact via WSL/Docker tools rather than raw deletion."
            } else {
                "Large standalone file discovered during drive scan; verify before deleting."
            };
            review_items.push(FindingItem {
                id: String::new(),
                category: Category::ReviewCarefully,
                title: format!("Large File: {}", name),
                path: fc.path,
                size_bytes: fc.size_bytes,
                file_count: 1,
                reason: reason.to_string(),
                action: if is_vm_disk {
                    CleanupAction::ProtectedSystemNote {
                        guidance: "Compact or move using WSL/Docker/Hyper-V tooling instead of raw file delete.".to_string(),
                    }
                } else {
                    CleanupAction::DeleteSingleFile
                },
                requires_admin: norm.contains("\\windows\\") || norm.contains("\\programdata\\"),
                recommended: false,
                selectable: !is_vm_disk,
                selected: false,
            });
        }
    }

    // 5. Large discovered folders not already represented (leaf-most large folders to avoid redundant parent+child clutter)
    let mut extra_folder_count = 0usize;
    let mut candidate_folders: Vec<DirStat> = Vec::new();
    for ds in large_folders {
        let norm = normalize_win_path(&ds.path);
        if seen_paths.contains(&norm)
            || is_protected_path(&ds.path)
            || is_foreign_user_profile_path(&norm, drive)
        {
            continue;
        }
        if is_under_any(&norm, &covered_norm_paths) {
            continue;
        }
        // Skip generic parent containers like Users\<name>\AppData\Local\Microsoft or Program Files\... if we want leaf-level
        let parts: Vec<&str> = norm.split('\\').collect();
        if parts.len() <= 2 && matches!(parts.get(1).copied(), Some("windows" | "users" | "program files" | "program files (x86)" | "programdata")) {
            continue;
        }
        // Skip Windows core dirs
        if norm.contains("\\windows\\system32")
            || norm.contains("\\windows\\syswow64")
            || norm.contains("\\windows\\servicing")
            || norm.contains("\\windows\\assembly")
            || norm.contains("\\windows\\microsoft.net")
        {
            continue;
        }
        candidate_folders.push(ds);
    }

    // Prefer deeper specific folders over broad parents when both are huge (>= 500 MB)
    let candidate_norms: Vec<String> = candidate_folders
        .iter()
        .map(|d| normalize_win_path(&d.path))
        .collect();

    for (idx, ds) in candidate_folders.iter().enumerate() {
        if extra_folder_count >= 25 {
            break;
        }
        let norm = &candidate_norms[idx];
        // Skip if a more specific child folder inside candidate_folders captures >= 65% of this folder's size
        let has_dominant_child = candidate_folders.iter().enumerate().any(|(j, child)| {
            j != idx
                && candidate_norms[j].starts_with(&format!("{}\\", norm))
                && child.size_bytes * 100 >= ds.size_bytes * 65
        });
        if has_dominant_child {
            continue;
        }
        // Require >= 450 MB for general large folder review unless it's a known dev build dir
        let folder_name = ds
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| norm.clone());
        let lname = folder_name.to_ascii_lowercase();
        let is_dev_artifact = matches!(
            lname.as_str(),
            "node_modules" | "target" | ".venv" | "venv" | "__pycache__" | "dist" | "build"
        );
        if !is_dev_artifact && ds.size_bytes < 500 * 1024 * 1024 {
            continue;
        }

        seen_paths.insert(norm.clone());
        extra_folder_count += 1;

        let (title, reason, is_move) = if is_dev_artifact {
            (
                format!("Dev Build / Env Folder: {}", folder_name),
                "Project dependencies or build artifacts; can be rebuilt/reinstalled if project is inactive.".to_string(),
                false,
            )
        } else if norm.ends_with("\\downloads") {
            (
                format!("Large Folder: {}", folder_name),
                "User Downloads folder; review contents or move archives/installers to another drive.".to_string(),
                drive.is_system_drive,
            )
        } else {
            (
                format!("Large Folder: {}", folder_name),
                "Large folder discovered on drive. Review carefully before deleting or moving.".to_string(),
                false,
            )
        };

        if is_move {
            move_items.push(FindingItem {
                id: String::new(),
                category: Category::MoveToDrive,
                title,
                path: ds.path.clone(),
                size_bytes: ds.size_bytes,
                file_count: ds.file_count,
                reason,
                action: CleanupAction::MoveToOtherDrive { is_dir: true },
                requires_admin: false,
                recommended: false,
                selectable: true,
                selected: false,
            });
        } else {
            review_items.push(FindingItem {
                id: String::new(),
                category: Category::ReviewCarefully,
                title,
                path: ds.path.clone(),
                size_bytes: ds.size_bytes,
                file_count: ds.file_count,
                reason,
                action: CleanupAction::DeleteDirectory,
                requires_admin: norm.contains("\\windows\\")
                    || norm.contains("\\program files")
                    || norm.contains("\\programdata\\"),
                recommended: false,
                selectable: true,
                selected: false,
            });
        }
    }

    // Sort each category largest-first and assign sequential numbered IDs (A1.., M1.., R1..)
    safe_items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    move_items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    review_items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

    for (idx, item) in safe_items.iter_mut().enumerate() {
        item.id = format!("A{}", idx + 1);
    }
    for (idx, item) in move_items.iter_mut().enumerate() {
        item.id = format!("M{}", idx + 1);
    }
    for (idx, item) in review_items.iter_mut().enumerate() {
        item.id = format!("R{}", idx + 1);
    }

    let mut all = Vec::with_capacity(safe_items.len() + move_items.len() + review_items.len());
    all.extend(safe_items);
    all.extend(move_items);
    all.extend(review_items);
    all
}

fn is_under_any(norm_path: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|p| {
        norm_path == p || norm_path.starts_with(&format!("{}\\", p))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_user_profiles_are_isolated() {
        let drive = DriveInfo {
            letter: 'C',
            root: PathBuf::from("C:\\"),
            label: "System".to_string(),
            file_system: "NTFS".to_string(),
            total_bytes: 100,
            free_bytes: 50,
            used_bytes: 50,
            is_system_drive: true,
        };
        assert!(is_foreign_user_profile_path(
            "c:\\users\\__other_user_account__\\downloads\\secret.iso",
            &drive
        ));
        assert!(!is_foreign_user_profile_path("c:\\windows\\temp", &drive));
        if let Some(cur) = current_user_profile_on_drive(&drive) {
            let cur_sub = format!("{}\\appdata\\local\\temp", normalize_win_path(&cur));
            assert!(!is_foreign_user_profile_path(&cur_sub, &drive));
        }
    }
}
