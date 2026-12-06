use crate::drives::{enumerate_fixed_drives, is_protected_path, normalize_win_path, system_drive_letter};
use crate::model::format_bytes;
use chrono::Local;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Exact AutoCleaner.bat embedded internally inside the compiled Rust executable.
pub const EMBEDDED_AUTOCLEANER_BAT: &str = include_str!("../assets/AutoCleaner.bat");

#[derive(Debug, Clone)]
pub struct ScriptRunOutcome {
    pub exit_code: Option<i32>,
    pub log_contents: String,
    pub error_message: Option<String>,
}

fn run_bat_process(
    script_path: &Path,
    extra_arg: Option<&str>,
    run_as_admin: bool,
) -> std::io::Result<ExitStatus> {
    let script_str = script_path.to_string_lossy().into_owned();

    if run_as_admin {
        let escaped_script = script_str.replace('\'', "''");
        let arg_tail = extra_arg.map(|a| format!(" {}", a)).unwrap_or_default();
        let ps_cmd = format!(
            "$p = Start-Process -FilePath 'cmd.exe' -ArgumentList '/c \"\"{}\"\"{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            escaped_script, arg_tail
        );
        Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps_cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
    } else {
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/c").arg(&script_str);
        if let Some(arg) = extra_arg {
            cmd.arg(arg);
        }
        cmd.creation_flags(CREATE_NO_WINDOW).status()
    }
}

fn parse_exit_status(status_res: std::io::Result<ExitStatus>) -> (Option<i32>, Option<String>) {
    match status_res {
        Ok(st) => {
            let code = st.code();
            let err = if !st.success() {
                Some(format!(
                    "Script exited with code {}. Check the log below for details.",
                    code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into())
                ))
            } else {
                None
            };
            (code, err)
        }
        Err(e) => (
            None,
            Some(format!(
                "Failed to launch cleanup script (or UAC was cancelled): {}",
                e
            )),
        ),
    }
}

/// Runs a generated Phase 2 .bat script either directly or elevated (UAC prompt).
pub fn execute_batch_script(
    script_path: &Path,
    log_path: &Path,
    run_as_admin: bool,
) -> ScriptRunOutcome {
    let status_res = run_bat_process(script_path, Some("/nopause"), run_as_admin);
    let (exit_code, error_message) = parse_exit_status(status_res);

    let log_contents = std::fs::read_to_string(log_path).unwrap_or_else(|e| {
        format!("(Could not read log file at {}: {})", log_path.display(), e)
    });

    ScriptRunOutcome {
        exit_code,
        log_contents,
        error_message,
    }
}

/// Verifies that environment-derived cache/temp directories are strictly temp/cache locations
/// and never resolve to drive roots, user profile roots, personal folders, or core Windows folders.
pub fn validate_autoclean_env_paths() -> Result<(), String> {
    let personal_segments = [
        "\\documents",
        "\\desktop",
        "\\downloads",
        "\\pictures",
        "\\videos",
        "\\music",
        "\\onedrive",
    ];

    let check_var_path = |var_name: &str, subpath: Option<&str>| -> Result<(), String> {
        let Ok(val) = std::env::var(var_name) else {
            return Ok(());
        };
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(format!("Environment variable %{}% is empty.", var_name));
        }
        let target = match subpath {
            Some(sub) => PathBuf::from(trimmed).join(sub),
            None => PathBuf::from(trimmed),
        };
        if is_protected_path(&target) {
            return Err(format!(
                "Safety block: %{}% target '{}' points to a protected Windows/user root.",
                var_name,
                target.display()
            ));
        }
        let norm = normalize_win_path(&target);
        if personal_segments
            .iter()
            .any(|seg| norm.ends_with(seg) || norm.contains(&format!("{}\\", seg)))
        {
            return Err(format!(
                "Safety block: %{}% target '{}' overlaps a personal user folder.",
                var_name,
                target.display()
            ));
        }
        Ok(())
    };

    check_var_path("SystemRoot", Some("Temp"))?;
    check_var_path("SystemRoot", Some("Prefetch"))?;
    check_var_path("SystemRoot", Some("SoftwareDistribution\\Download"))?;
    check_var_path("TEMP", None)?;
    check_var_path("LOCALAPPDATA", Some("Microsoft\\Windows\\INetCache"))?;
    check_var_path("LOCALAPPDATA", Some("D3DSCache"))?;
    check_var_path("ProgramData", Some("Microsoft\\Windows\\WER"))?;
    Ok(())
}

/// Runs the internally embedded AutoCleaner.bat from a safe directory outside %TEMP%
/// so clearing %TEMP% does not delete the running batch file, and records a full log.
pub fn execute_embedded_autocleaner(log_path: &Path, run_as_admin: bool) -> ScriptRunOutcome {
    if let Err(safety_err) = validate_autoclean_env_paths() {
        return ScriptRunOutcome {
            exit_code: None,
            log_contents: safety_err.clone(),
            error_message: Some(safety_err),
        };
    }

    let runner_dir = autoclean_scratch_dir();
    if let Err(e) = std::fs::create_dir_all(&runner_dir) {
        return ScriptRunOutcome {
            exit_code: None,
            log_contents: String::new(),
            error_message: Some(format!("Failed to prepare AutoClean runner folder: {}", e)),
        };
    }

    let internal_bat = runner_dir.join("AutoCleaner_internal.bat");
    let crlf_script = EMBEDDED_AUTOCLEANER_BAT.replace("\r\n", "\n").replace('\n', "\r\n");
    if let Err(e) = std::fs::write(&internal_bat, crlf_script.as_bytes()) {
        return ScriptRunOutcome {
            exit_code: None,
            log_contents: String::new(),
            error_message: Some(format!("Failed to stage embedded AutoCleaner.bat: {}", e)),
        };
    }

    let sys_letter = system_drive_letter();
    let free_before = system_drive_free_bytes(sys_letter);
    let started = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let status_res = run_bat_process(&internal_bat, None, run_as_admin);
    let (exit_code, error_message) = parse_exit_status(status_res);

    let _ = std::fs::remove_file(&internal_bat);

    let free_after = system_drive_free_bytes(sys_letter);
    let freed_bytes = free_after.saturating_sub(free_before);
    let finished = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let log_contents = format!(
        "============================================================\r\n\
         PRUNE AutoClean (Caches & Temps Only)\r\n\
         Started:  {}\r\n\
         Finished: {}\r\n\
         Elevated: {}\r\n\
         ExitCode: {}\r\n\
         ------------------------------------------------------------\r\n\
         Cache & Temp Targets Cleaned:\r\n\
           - %SystemRoot%\\Temp\r\n\
           - %TEMP%\r\n\
           - %SystemRoot%\\Prefetch\r\n\
           - %SystemRoot%\\SoftwareDistribution\\Download\r\n\
           - %LOCALAPPDATA%\\Microsoft\\Windows\\INetCache\r\n\
           - %LOCALAPPDATA%\\D3DSCache, NVIDIA\\DXCache, NVIDIA\\GLCache, AMD\\DxCache\r\n\
           - %LOCALAPPDATA%\\CrashDumps & WER (%LOCALAPPDATA% / %ProgramData%)\r\n\
           - %LOCALAPPDATA%\\Microsoft\\Windows\\Explorer\\thumbcache_*.db\r\n\
         Preserved (Untouched):\r\n\
           - Personal files, Recent/Quick Access history, Recycle Bin,\r\n\
             browser profiles/passwords, installed apps, dev environments.\r\n\
         ------------------------------------------------------------\r\n\
         System Drive ({}:\\) Free BEFORE: {}\r\n\
         System Drive ({}:\\) Free AFTER:  {}\r\n\
         Estimated Space Freed:           {}\r\n\
         ============================================================\r\n",
        started,
        finished,
        if run_as_admin { "Yes" } else { "No" },
        exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "N/A".to_string()),
        sys_letter,
        format_bytes(free_before),
        sys_letter,
        format_bytes(free_after),
        format_bytes(freed_bytes),
    );

    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(log_path, log_contents.as_bytes());

    ScriptRunOutcome {
        exit_code,
        log_contents,
        error_message,
    }
}

fn autoclean_scratch_dir() -> PathBuf {
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local_app).join("PRUNE");
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        return PathBuf::from(profile).join("Documents").join("PRUNE");
    }
    PathBuf::from(".")
}

fn system_drive_free_bytes(sys_letter: char) -> u64 {
    enumerate_fixed_drives()
        .into_iter()
        .find(|d| d.letter == sys_letter)
        .map(|d| d.free_bytes)
        .unwrap_or(0)
}

pub fn open_in_explorer_select(path: &Path) {
    let arg = format!("/select,{}", path.to_string_lossy());
    let _ = Command::new("explorer.exe").arg(arg).spawn();
}

pub fn open_folder_in_explorer(folder: &Path) {
    let _ = Command::new("explorer.exe").arg(folder).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_autocleaner_only_targets_caches_and_temps() {
        let lower = EMBEDDED_AUTOCLEANER_BAT.to_ascii_lowercase();
        // Required safe temp/cache targets
        assert!(lower.contains("%systemroot%\\temp"));
        assert!(lower.contains("\"%temp%\""));
        assert!(lower.contains("%systemroot%\\prefetch"));
        assert!(lower.contains("%systemroot%\\softwaredistribution\\download"));
        assert!(lower.contains("%localappdata%\\d3dscache"));
        assert!(lower.contains("thumbcache_*.db"));

        // Must use junction-safe deletion (/a:d-l and /a:-l) and env var guards
        assert!(lower.contains("/a:d-l"));
        assert!(lower.contains("/a:-l"));
        assert!(lower.contains("if defined temp"));

        // Must NOT touch personal/history/recycle/system-critical locations in deletion commands
        for line in lower.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("::") || trimmed.starts_with("rem ") {
                continue;
            }
            assert!(!trimmed.contains("recent"), "Must not wipe Recent history: {}", line);
            assert!(!trimmed.contains("$recycle.bin"), "Must not touch Recycle Bin: {}", line);
            assert!(!trimmed.contains("documents"), "Must not touch Documents: {}", line);
            assert!(!trimmed.contains("downloads"), "Must not touch Downloads: {}", line);
            assert!(!trimmed.contains("desktop"), "Must not touch Desktop: {}", line);
            assert!(!trimmed.contains("system32"), "Must not touch System32: {}", line);
            assert!(!trimmed.contains("winsxs"), "Must not touch WinSxS: {}", line);
        }
    }

    #[test]
    fn autoclean_env_validation_passes_on_standard_windows_env() {
        validate_autoclean_env_paths().expect("Standard Windows env vars should validate safely");
    }
}
