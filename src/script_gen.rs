use crate::drives::is_protected_path;
use crate::model::{format_bytes, Category, CleanupAction, FindingItem, ScanReport};
use chrono::Local;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Parses user-entered ID expressions like "A1-A12, A15, M1" or "all-safe".
pub fn parse_id_selection(input: &str, items: &[FindingItem]) -> Result<Vec<usize>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter item IDs such as A1-A5, A8, M1".to_string());
    }

    if trimmed.eq_ignore_ascii_case("all-safe") || trimmed.eq_ignore_ascii_case("safe") {
        let indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.selectable && it.category == Category::SafeToRemove)
            .map(|(idx, _)| idx)
            .collect();
        return Ok(indices);
    }

    let mut chosen = HashSet::new();

    for token in trimmed.split([',', ';', ' ']).filter(|s| !s.is_empty()) {
        let upper = token.to_ascii_uppercase();
        if let Some((start_str, end_str)) = upper.split_once('-').or_else(|| upper.split_once("..")) {
            let (p1, n1) = split_id(start_str)?;
            let (p2, n2) = split_id(end_str)?;
            if p1 != p2 {
                return Err(format!(
                    "Range '{}' must use the same category prefix (e.g. A1-A5).",
                    token
                ));
            }
            let (lo, hi) = if n1 <= n2 { (n1, n2) } else { (n2, n1) };
            let mut matched_any = false;
            for n in lo..=hi {
                let target_id = format!("{}{}", p1, n);
                if let Some((idx, item)) = items.iter().enumerate().find(|(_, it)| it.id == target_id) {
                    if item.selectable {
                        chosen.insert(idx);
                        matched_any = true;
                    }
                }
            }
            if !matched_any {
                return Err(format!("No selectable items matched range '{}'.", token));
            }
        } else {
            let (p, n) = split_id(&upper)?;
            let target_id = format!("{}{}", p, n);
            match items.iter().enumerate().find(|(_, it)| it.id == target_id) {
                Some((idx, item)) => {
                    if !item.selectable {
                        return Err(format!(
                            "Item {} is system-protected and cannot be deleted via batch script.",
                            target_id
                        ));
                    }
                    chosen.insert(idx);
                }
                None => return Err(format!("Unknown item ID '{}'.", target_id)),
            }
        }
    }

    let mut result: Vec<usize> = chosen.into_iter().collect();
    result.sort_unstable();
    Ok(result)
}

fn split_id(raw: &str) -> Result<(char, usize), String> {
    let mut chars = raw.chars();
    let prefix = chars
        .next()
        .ok_or_else(|| format!("Invalid item ID '{}'.", raw))?;
    if !matches!(prefix, 'A' | 'M' | 'R') {
        return Err(format!(
            "Invalid ID prefix in '{}' (expected A, M, or R).",
            raw
        ));
    }
    let num: usize = chars
        .as_str()
        .parse()
        .map_err(|_| format!("Invalid item number in '{}'.", raw))?;
    if num == 0 {
        return Err(format!("Item number must be >= 1 in '{}'.", raw));
    }
    Ok((prefix, num))
}

/// Escapes characters that could confuse cmd.exe inside double quotes.
fn sanitize_batch_path(p: &Path) -> Result<String, String> {
    let s = p.to_string_lossy().into_owned();
    if s.contains('"') || s.contains('\n') || s.contains('\r') {
        return Err(format!("Unsafe characters in path: {}", s));
    }
    // Escape '%' as '%%' for batch scripts so literal paths containing '%' are not expanded
    Ok(s.replace('%', "%%"))
}

pub fn generate_batch_script(
    report: &ScanReport,
    move_dest_root: Option<&Path>,
    script_path: &Path,
    log_path: &Path,
) -> Result<String, String> {
    let selected: Vec<&FindingItem> = report.items.iter().filter(|i| i.selected).collect();
    if selected.is_empty() {
        return Err("No items selected. Approve at least one item first.".to_string());
    }

    let needs_move_dest = selected
        .iter()
        .any(|i| matches!(i.action, CleanupAction::MoveToOtherDrive { .. }));
    if needs_move_dest {
        let dest = move_dest_root
            .ok_or_else(|| "Select a destination drive/folder for Move (M) items.".to_string())?;
        let dest_letter = dest
            .to_string_lossy()
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase());
        if dest_letter == Some(report.drive.letter) {
            return Err(format!(
                "Destination for Move items must be on a different drive than {}:\\.",
                report.drive.letter
            ));
        }
    }

    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let log_escaped = sanitize_batch_path(log_path)?;
    let approved_ids: Vec<&str> = selected.iter().map(|i| i.id.as_str()).collect();

    let mut out = String::new();
    out.push_str("@echo off\r\n");
    out.push_str("setlocal EnableExtensions EnableDelayedExpansion\r\n");
    out.push_str("chcp 65001 >nul 2>&1\r\n");
    out.push_str("\r\n");
    out.push_str("REM ============================================================================\r\n");
    out.push_str("REM PRUNE - Approved Phase 2 Cleanup Script\r\n");
    out.push_str(&format!("REM Generated: {}\r\n", now));
    out.push_str(&format!("REM Target Drive: {}:\\\r\n", report.drive.letter));
    out.push_str(&format!("REM Approved IDs: {}\r\n", approved_ids.join(", ")));
    out.push_str(&format!(
        "REM Estimated Delete: {} | Estimated Move: {}\r\n",
        format_bytes(report.selected_delete_bytes()),
        format_bytes(report.selected_move_bytes())
    ));
    out.push_str("REM ============================================================================\r\n\r\n");

    out.push_str(&format!("set \"LOGFILE={}\"\r\n", log_escaped));
    out.push_str("set \"NOPAUSE=0\"\r\n");
    out.push_str("if /I \"%~1\"==\"/nopause\" set \"NOPAUSE=1\"\r\n");
    out.push_str("set \"IS_ADMIN=0\"\r\n");
    out.push_str("net session >nul 2>&1 && set \"IS_ADMIN=1\"\r\n\r\n");

    out.push_str("echo ============================================================ > \"%LOGFILE%\"\r\n");
    out.push_str(&format!(
        "echo PRUNE Run Started: %DATE% %TIME% >> \"%LOGFILE%\"\r\n"
    ));
    out.push_str(&format!(
        "echo Target Drive: {}:\\ ^| Approved: {} >> \"%LOGFILE%\"\r\n",
        report.drive.letter,
        approved_ids.join(", ")
    ));
    out.push_str("echo Admin Mode: %IS_ADMIN% >> \"%LOGFILE%\"\r\n");
    out.push_str("echo ============================================================ >> \"%LOGFILE%\"\r\n\r\n");

    out.push_str(&format!(
        "echo [INFO] Recording free space before cleanup on {}:\\...\r\n",
        report.drive.letter
    ));
    out.push_str(&format!(
        "powershell -NoProfile -Command \"$d = Get-PSDrive -Name '{}' -ErrorAction SilentlyContinue; if ($d) {{ 'Free BEFORE: ' + [math]::Round($d.Free / 1GB, 3) + ' GB' }}\" >> \"%LOGFILE%\" 2>&1\r\n\r\n",
        report.drive.letter
    ));

    if report.any_selected_requires_admin() {
        out.push_str("if \"%IS_ADMIN%\"==\"0\" (\r\n");
        out.push_str("    echo [WARN] Not running as Administrator. Some Windows system caches may be skipped.\r\n");
        out.push_str("    echo [WARN] Not running as Administrator. Some Windows system caches may be skipped. >> \"%LOGFILE%\"\r\n");
        out.push_str(")\r\n\r\n");
    }

    for item in selected {
        if is_protected_path(&item.path) {
            return Err(format!(
                "Safety block triggered: '{}' is a protected Windows path.",
                item.path.display()
            ));
        }

        let safe_path = sanitize_batch_path(&item.path)?;
        out.push_str(&format!(
            "REM [{}] {} ({})\r\n",
            item.id,
            item.title,
            format_bytes(item.size_bytes)
        ));
        out.push_str(&format!(
            "echo [{}] Processing: {}\r\n",
            item.id, safe_path
        ));
        out.push_str(&format!(
            "echo. >> \"%LOGFILE%\" & echo [{}] {} - \"{}\" >> \"%LOGFILE%\"\r\n",
            item.id, item.title, safe_path
        ));

        match &item.action {
            CleanupAction::ClearFolderContents => {
                out.push_str(&format!("if exist \"{}\" (\r\n", safe_path));
                out.push_str(&format!(
                    "    del /f /s /q \"{}\\*\" >> \"%LOGFILE%\" 2>&1\r\n",
                    safe_path
                ));
                out.push_str(&format!(
                    "    for /d %%D in (\"{}\\*\") do rmdir /s /q \"%%D\" >> \"%LOGFILE%\" 2>&1\r\n",
                    safe_path
                ));
                out.push_str(&format!(
                    "    echo [{}] Completed folder cleanup. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str(") else (\r\n");
                out.push_str(&format!(
                    "    echo [{}] Skipped - path not found. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str(")\r\n\r\n");
            }
            CleanupAction::DeleteDirectory => {
                out.push_str(&format!("if exist \"{}\" (\r\n", safe_path));
                out.push_str(&format!(
                    "    rmdir /s /q \"{}\" >> \"%LOGFILE%\" 2>&1\r\n",
                    safe_path
                ));
                out.push_str(&format!("    if exist \"{}\" (\r\n", safe_path));
                out.push_str(&format!(
                    "        echo [{}] Partial or locked files remained. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str("    ) else (\r\n");
                out.push_str(&format!(
                    "        echo [{}] Directory removed successfully. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str("    )\r\n");
                out.push_str(") else (\r\n");
                out.push_str(&format!(
                    "    echo [{}] Skipped - path not found. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str(")\r\n\r\n");
            }
            CleanupAction::DeleteMatchingFiles { prefix, suffix } => {
                let exact_pattern = format!("{}\\{}*{}", safe_path, prefix, suffix);
                out.push_str(&format!("if exist \"{}\" (\r\n", safe_path));
                out.push_str(&format!(
                    "    del /f /q \"{}\" >> \"%LOGFILE%\" 2>&1\r\n",
                    exact_pattern
                ));
                out.push_str(&format!("    if exist \"{}\" (\r\n", exact_pattern));
                out.push_str(&format!(
                    "        echo [{}] Partial cleanup - some matching files are locked or in use by Windows ^(e.g. Explorer^) and were skipped. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str("    ) else (\r\n");
                out.push_str(&format!(
                    "        echo [{}] Matching cache files cleared. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str("    )\r\n");
                out.push_str(") else (\r\n");
                out.push_str(&format!(
                    "    echo [{}] Skipped - path not found. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str(")\r\n\r\n");
            }
            CleanupAction::DeleteSingleFile => {
                out.push_str(&format!("if exist \"{}\" (\r\n", safe_path));
                out.push_str(&format!(
                    "    del /f /q \"{}\" >> \"%LOGFILE%\" 2>&1\r\n",
                    safe_path
                ));
                out.push_str(&format!("    if exist \"{}\" (\r\n", safe_path));
                out.push_str(&format!(
                    "        echo [{}] Failed or file in use. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str("    ) else (\r\n");
                out.push_str(&format!(
                    "        echo [{}] File removed successfully. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str("    )\r\n");
                out.push_str(") else (\r\n");
                out.push_str(&format!(
                    "    echo [{}] Skipped - file not found. >> \"%LOGFILE%\"\r\n",
                    item.id
                ));
                out.push_str(")\r\n\r\n");
            }
            CleanupAction::EmptyRecycleBin { drive_letter } => {
                out.push_str(&format!(
                    "powershell -NoProfile -Command \"Clear-RecycleBin -DriveLetter '{}' -Force -ErrorAction SilentlyContinue\" >> \"%LOGFILE%\" 2>&1\r\n",
                    drive_letter
                ));
                out.push_str(&format!(
                    "echo [{}] Recycle Bin emptied for {}:\\. >> \"%LOGFILE%\"\r\n\r\n",
                    item.id, drive_letter
                ));
            }
            CleanupAction::MoveToOtherDrive { is_dir } => {
                let dest_root = move_dest_root.unwrap();
                let leaf_name = item
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("Moved_{}", item.id));
                if *is_dir {
                    let dst_dir = dest_root.join(&leaf_name);
                    let safe_dst = sanitize_batch_path(&dst_dir)?;
                    out.push_str(&format!("if exist \"{}\" (\r\n", safe_path));
                    out.push_str(&format!("    if not exist \"{}\" mkdir \"{}\"\r\n", safe_dst, safe_dst));
                    out.push_str(&format!(
                        "    robocopy \"{}\" \"{}\" /MOVE /E /COPY:DAT /XJ /R:1 /W:1 /NP /NFL /NDL >> \"%LOGFILE%\" 2>&1\r\n",
                        safe_path, safe_dst
                    ));
                    out.push_str("    if !ERRORLEVEL! LEQ 7 (\r\n");
                    out.push_str(&format!(
                        "        echo [{}] Moved folder to \"{}\" ^(robocopy code !ERRORLEVEL!^). >> \"%LOGFILE%\"\r\n",
                        item.id, safe_dst
                    ));
                    out.push_str("    ) else (\r\n");
                    out.push_str(&format!(
                        "        echo [{}] ERROR moving folder ^(robocopy code !ERRORLEVEL!^). >> \"%LOGFILE%\"\r\n",
                        item.id
                    ));
                    out.push_str("    )\r\n");
                    out.push_str(") else (\r\n");
                    out.push_str(&format!(
                        "    echo [{}] Skipped - source folder not found. >> \"%LOGFILE%\"\r\n",
                        item.id
                    ));
                    out.push_str(")\r\n\r\n");
                } else {
                    let src_parent = item.path.parent().unwrap_or(&report.drive.root);
                    let safe_parent = sanitize_batch_path(src_parent)?;
                    let safe_dst_root = sanitize_batch_path(dest_root)?;
                    let safe_leaf = sanitize_batch_path(Path::new(&leaf_name))?;
                    out.push_str(&format!("if exist \"{}\" (\r\n", safe_path));
                    out.push_str(&format!(
                        "    if not exist \"{}\" mkdir \"{}\"\r\n",
                        safe_dst_root, safe_dst_root
                    ));
                    out.push_str(&format!(
                        "    robocopy \"{}\" \"{}\" \"{}\" /MOV /COPY:DAT /R:1 /W:1 /NP >> \"%LOGFILE%\" 2>&1\r\n",
                        safe_parent, safe_dst_root, safe_leaf
                    ));
                    out.push_str("    if !ERRORLEVEL! LEQ 7 (\r\n");
                    out.push_str(&format!(
                        "        echo [{}] Moved file to \"{}\" ^(robocopy code !ERRORLEVEL!^). >> \"%LOGFILE%\"\r\n",
                        item.id, safe_dst_root
                    ));
                    out.push_str("    ) else (\r\n");
                    out.push_str(&format!(
                        "        echo [{}] ERROR moving file ^(robocopy code !ERRORLEVEL!^). >> \"%LOGFILE%\"\r\n",
                        item.id
                    ));
                    out.push_str("    )\r\n");
                    out.push_str(") else (\r\n");
                    out.push_str(&format!(
                        "    echo [{}] Skipped - source file not found. >> \"%LOGFILE%\"\r\n",
                        item.id
                    ));
                    out.push_str(")\r\n\r\n");
                }
            }
            CleanupAction::ProtectedSystemNote { .. } => {
                return Err(format!(
                    "Protected system item {} cannot be added to a cleanup batch script.",
                    item.id
                ));
            }
        }
    }

    out.push_str("echo. >> \"%LOGFILE%\"\r\n");
    out.push_str(&format!(
        "powershell -NoProfile -Command \"$d = Get-PSDrive -Name '{}' -ErrorAction SilentlyContinue; if ($d) {{ 'Free AFTER:  ' + [math]::Round($d.Free / 1GB, 3) + ' GB' }}\" >> \"%LOGFILE%\" 2>&1\r\n",
        report.drive.letter
    ));
    out.push_str("echo Cleanup Finished: %DATE% %TIME% >> \"%LOGFILE%\"\r\n");
    out.push_str("echo ============================================================ >> \"%LOGFILE%\"\r\n");
    out.push_str("echo.\r\n");
    out.push_str("echo [DONE] Cleanup complete. Log written to: \"%LOGFILE%\"\r\n");
    out.push_str("if \"%NOPAUSE%\"==\"0\" pause\r\n");
    out.push_str("exit /b 0\r\n");

    if let Some(parent) = script_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create script directory: {}", e))?;
    }
    std::fs::write(script_path, out.as_bytes())
        .map_err(|e| format!("Failed to write batch file: {}", e))?;

    Ok(out)
}

pub fn export_markdown_report(report: &ScanReport, dest: &Path) -> Result<(), String> {
    let mut md = String::new();
    md.push_str(&format!(
        "# Storage Analysis Report — {}:\\ ({})\n\n",
        report.drive.letter,
        if report.drive.label.is_empty() {
            "Local Disk"
        } else {
            &report.drive.label
        }
    ));
    md.push_str(&format!(
        "- **Total:** {} | **Used:** {} | **Free:** {}\n",
        format_bytes(report.drive.total_bytes),
        format_bytes(report.drive.used_bytes),
        format_bytes(report.drive.free_bytes)
    ));
    md.push_str(&format!(
        "- **Scanned:** {} files, {} folders in {:.2}s\n\n",
        report.total_files_scanned, report.total_dirs_scanned, report.duration_secs
    ));

    md.push_str("## Top-Level Folders\n\n");
    for f in report.top_level_folders.iter().take(12) {
        md.push_str(&format!(
            "- `{}` — **{}** ({} files)\n",
            f.path.display(),
            format_bytes(f.size_bytes),
            f.file_count
        ));
    }

    for cat in [
        Category::SafeToRemove,
        Category::MoveToDrive,
        Category::ReviewCarefully,
    ] {
        md.push_str(&format!("\n## {}\n\n", cat.label()));
        let cat_items: Vec<&FindingItem> =
            report.items.iter().filter(|i| i.category == cat).collect();
        if cat_items.is_empty() {
            md.push_str("_No items found in this category._\n");
            continue;
        }
        for item in cat_items {
            md.push_str(&format!(
                "- **[{}]** {} — **{}** (`{}`)\n  - {}\n",
                item.id,
                item.title,
                format_bytes(item.size_bytes),
                item.path.display(),
                item.reason
            ));
        }
    }

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create output folder: {}", e))?;
    }
    std::fs::write(dest, md.as_bytes()).map_err(|e| format!("Failed to write report: {}", e))?;
    Ok(())
}

pub fn default_scripts_dir() -> PathBuf {
    if let Ok(docs) = std::env::var("USERPROFILE") {
        return PathBuf::from(docs).join("Documents").join("PRUNE");
    }
    PathBuf::from(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DriveInfo, FolderSummary};

    fn sample_items() -> Vec<FindingItem> {
        vec![
            FindingItem {
                id: "A1".to_string(),
                category: Category::SafeToRemove,
                title: "Windows Temp".to_string(),
                path: PathBuf::from("C:\\Windows\\Temp"),
                size_bytes: 1024 * 1024 * 100,
                file_count: 50,
                reason: "Temp".to_string(),
                action: CleanupAction::ClearFolderContents,
                requires_admin: true,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "A2".to_string(),
                category: Category::SafeToRemove,
                title: "User Temp".to_string(),
                path: PathBuf::from("C:\\Users\\Demo\\AppData\\Local\\Temp"),
                size_bytes: 1024 * 1024 * 50,
                file_count: 20,
                reason: "User temp".to_string(),
                action: CleanupAction::ClearFolderContents,
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: false,
            },
            FindingItem {
                id: "R1".to_string(),
                category: Category::ReviewCarefully,
                title: "Pagefile".to_string(),
                path: PathBuf::from("C:\\pagefile.sys"),
                size_bytes: 1024 * 1024 * 1024,
                file_count: 1,
                reason: "Protected".to_string(),
                action: CleanupAction::ProtectedSystemNote {
                    guidance: "Keep".to_string(),
                },
                requires_admin: true,
                recommended: false,
                selectable: false,
                selected: false,
            },
        ]
    }

    #[test]
    fn parses_ranges_and_blocks_non_selectable() {
        let items = sample_items();
        let parsed = parse_id_selection("A1-A2", &items).unwrap();
        assert_eq!(parsed, vec![0, 1]);

        let err = parse_id_selection("R1", &items).unwrap_err();
        assert!(err.contains("system-protected"));
    }

    #[test]
    fn generates_safe_batch_script_only_for_selected() {
        let items = sample_items();
        let report = ScanReport {
            drive: DriveInfo {
                letter: 'C',
                root: PathBuf::from("C:\\"),
                label: "OS".to_string(),
                file_system: "NTFS".to_string(),
                total_bytes: 100_000_000_000,
                free_bytes: 40_000_000_000,
                used_bytes: 60_000_000_000,
                is_system_drive: true,
            },
            duration_secs: 1.2,
            total_files_scanned: 100,
            total_dirs_scanned: 10,
            total_bytes_scanned: 150_000_000,
            skipped_access_denied: 0,
            skipped_reparse_points: 0,
            cancelled: false,
            top_level_folders: vec![FolderSummary {
                name: "Windows".to_string(),
                path: PathBuf::from("C:\\Windows"),
                size_bytes: 20_000_000_000,
                file_count: 1000,
            }],
            items,
        };

        let tmp = std::env::temp_dir().join("wdc_test_gen");
        let bat = tmp.join("test_cleanup.bat");
        let log = tmp.join("test_cleanup.log");
        let content = generate_batch_script(&report, None, &bat, &log).unwrap();
        assert!(content.contains("C:\\Windows\\Temp"));
        assert!(!content.contains("C:\\Users\\Demo\\AppData\\Local\\Temp"));
        assert!(!content.contains("pagefile.sys"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn executes_generated_batch_script_end_to_end_safely() {
        let sandbox = std::env::temp_dir().join("wdc_e2e_sandbox");
        let _ = std::fs::remove_dir_all(&sandbox);

        let clear_dir = sandbox.join("FakeTemp");
        let clear_sub = clear_dir.join("sub");
        let keep_file = sandbox.join("unapproved.txt");
        let del_file = sandbox.join("stale.dmp");
        let explorer_dir = sandbox.join("Explorer");

        std::fs::create_dir_all(&clear_sub).unwrap();
        std::fs::create_dir_all(&explorer_dir).unwrap();
        std::fs::write(clear_dir.join("a.tmp"), b"temp1").unwrap();
        std::fs::write(clear_sub.join("b.tmp"), b"temp2").unwrap();
        std::fs::write(&keep_file, b"keep-me").unwrap();
        std::fs::write(&del_file, b"dump-bytes").unwrap();
        std::fs::write(explorer_dir.join("thumbcache_256.db"), b"thumb").unwrap();
        std::fs::write(explorer_dir.join("important.db"), b"keep").unwrap();

        let drive_letter = sandbox
            .to_string_lossy()
            .chars()
            .next()
            .unwrap_or('C')
            .to_ascii_uppercase();

        let items = vec![
            FindingItem {
                id: "A1".to_string(),
                category: Category::SafeToRemove,
                title: "Fake Temp".to_string(),
                path: clear_dir.clone(),
                size_bytes: 10,
                file_count: 2,
                reason: "Temp".to_string(),
                action: CleanupAction::ClearFolderContents,
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "A2".to_string(),
                category: Category::SafeToRemove,
                title: "Stale Dump".to_string(),
                path: del_file.clone(),
                size_bytes: 10,
                file_count: 1,
                reason: "Dump".to_string(),
                action: CleanupAction::DeleteSingleFile,
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "A3".to_string(),
                category: Category::SafeToRemove,
                title: "Thumbcache".to_string(),
                path: explorer_dir.clone(),
                size_bytes: 5,
                file_count: 1,
                reason: "Cache".to_string(),
                action: CleanupAction::DeleteMatchingFiles {
                    prefix: "thumbcache_".to_string(),
                    suffix: ".db".to_string(),
                },
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "A4".to_string(),
                category: Category::SafeToRemove,
                title: "Unapproved".to_string(),
                path: keep_file.clone(),
                size_bytes: 7,
                file_count: 1,
                reason: "Unapproved".to_string(),
                action: CleanupAction::DeleteSingleFile,
                requires_admin: false,
                recommended: false,
                selectable: true,
                selected: false,
            },
        ];

        let report = ScanReport {
            drive: DriveInfo {
                letter: drive_letter,
                root: PathBuf::from(format!("{}:\\", drive_letter)),
                label: "Test".to_string(),
                file_system: "NTFS".to_string(),
                total_bytes: 100_000_000_000,
                free_bytes: 40_000_000_000,
                used_bytes: 60_000_000_000,
                is_system_drive: false,
            },
            duration_secs: 0.1,
            total_files_scanned: 6,
            total_dirs_scanned: 3,
            total_bytes_scanned: 32,
            skipped_access_denied: 0,
            skipped_reparse_points: 0,
            cancelled: false,
            top_level_folders: vec![],
            items,
        };

        let bat = sandbox.join("run.bat");
        let log = sandbox.join("run.log");
        generate_batch_script(&report, None, &bat, &log).unwrap();

        let outcome = crate::runner::execute_batch_script(&bat, &log, false);
        assert_eq!(outcome.exit_code, Some(0));
        assert!(clear_dir.exists(), "ClearFolderContents should keep root dir");
        assert!(!clear_dir.join("a.tmp").exists(), "Temp file should be deleted");
        assert!(!clear_sub.exists(), "Temp subdir should be deleted");
        assert!(!del_file.exists(), "Approved file should be deleted");
        assert!(
            !explorer_dir.join("thumbcache_256.db").exists(),
            "Matching thumbcache file should be deleted"
        );
        assert!(
            explorer_dir.join("important.db").exists(),
            "Non-matching file in Explorer dir must remain"
        );
        assert!(keep_file.exists(), "Unapproved item must remain untouched");
        assert!(outcome.log_contents.contains("Free BEFORE:"));
        assert!(outcome.log_contents.contains("Free AFTER:"));
        assert!(outcome.log_contents.contains("[A3] Matching cache files cleared."));

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[cfg(windows)]
    #[test]
    fn reports_partial_cleanup_when_matching_file_is_locked() {
        use std::os::windows::fs::OpenOptionsExt;

        let sandbox = std::env::temp_dir().join("wdc_locked_thumbcache_test");
        let _ = std::fs::remove_dir_all(&sandbox);
        let explorer_dir = sandbox.join("Explorer");
        std::fs::create_dir_all(&explorer_dir).unwrap();

        let unlocked_file = explorer_dir.join("thumbcache_256.db");
        let locked_file = explorer_dir.join("thumbcache_idx.db");
        std::fs::write(&unlocked_file, b"unlocked").unwrap();
        std::fs::write(&locked_file, b"locked").unwrap();

        // Hold an exclusive lock (share_mode = 0) to simulate explorer.exe locking thumbcache_idx.db
        let locked_handle = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&locked_file)
            .unwrap();

        let drive_letter = sandbox
            .to_string_lossy()
            .chars()
            .next()
            .unwrap_or('C')
            .to_ascii_uppercase();

        let items = vec![FindingItem {
            id: "A2".to_string(),
            category: Category::SafeToRemove,
            title: "Thumbnail Cache".to_string(),
            path: explorer_dir.clone(),
            size_bytes: 14,
            file_count: 2,
            reason: "Cache".to_string(),
            action: CleanupAction::DeleteMatchingFiles {
                prefix: "thumbcache_".to_string(),
                suffix: ".db".to_string(),
            },
            requires_admin: false,
            recommended: true,
            selectable: true,
            selected: true,
        }];

        let report = ScanReport {
            drive: DriveInfo {
                letter: drive_letter,
                root: PathBuf::from(format!("{}:\\", drive_letter)),
                label: "Test".to_string(),
                file_system: "NTFS".to_string(),
                total_bytes: 100_000_000_000,
                free_bytes: 40_000_000_000,
                used_bytes: 60_000_000_000,
                is_system_drive: false,
            },
            duration_secs: 0.1,
            total_files_scanned: 2,
            total_dirs_scanned: 1,
            total_bytes_scanned: 14,
            skipped_access_denied: 0,
            skipped_reparse_points: 0,
            cancelled: false,
            top_level_folders: vec![],
            items,
        };

        let bat = sandbox.join("run.bat");
        let log = sandbox.join("run.log");
        generate_batch_script(&report, None, &bat, &log).unwrap();

        let outcome = crate::runner::execute_batch_script(&bat, &log, false);
        assert_eq!(outcome.exit_code, Some(0));
        assert!(!unlocked_file.exists(), "Unlocked thumbcache file should be deleted");
        assert!(locked_file.exists(), "Locked thumbcache file remains");
        assert!(
            outcome.log_contents.contains("[A2] Partial cleanup"),
            "Log should report partial cleanup rather than falsely claiming all files cleared:\n{}",
            outcome.log_contents
        );

        drop(locked_handle);
        let _ = std::fs::remove_dir_all(&sandbox);
    }
}
