use crate::model::DriveInfo;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};
use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

const DRIVE_FIXED: u32 = 3;

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn system_drive_letter() -> char {
    if let Ok(sys_drive) = std::env::var("SystemDrive") {
        if let Some(ch) = sys_drive.chars().next() {
            return ch.to_ascii_uppercase();
        }
    }
    'C'
}

pub fn enumerate_fixed_drives() -> Vec<DriveInfo> {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
    if len == 0 {
        return Vec::new();
    }

    let sys_letter = system_drive_letter();
    let mut drives = Vec::new();
    let slice = &buf[..(len as usize).min(buf.len())];

    for chunk in slice.split(|&c| c == 0) {
        if chunk.is_empty() {
            continue;
        }
        let root_str = String::from_utf16_lossy(chunk);
        let letter = match root_str.chars().next() {
            Some(c) if c.is_ascii_alphabetic() => c.to_ascii_uppercase(),
            _ => continue,
        };

        let mut wide_root: Vec<u16> = chunk.to_vec();
        wide_root.push(0);

        let drive_type = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
        if drive_type != DRIVE_FIXED {
            continue;
        }

        let (total_bytes, free_bytes) = query_disk_space(&wide_root);
        let (label, file_system) = query_volume_info(&wide_root);
        let used_bytes = total_bytes.saturating_sub(free_bytes);

        drives.push(DriveInfo {
            letter,
            root: PathBuf::from(&root_str),
            label,
            file_system,
            total_bytes,
            free_bytes,
            used_bytes,
            is_system_drive: letter == sys_letter,
        });
    }

    drives.sort_by_key(|d| (!d.is_system_drive, d.letter));
    drives
}

fn query_disk_space(wide_root: &[u16]) -> (u64, u64) {
    let mut free_avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide_root.as_ptr(),
            &mut free_avail,
            &mut total,
            &mut total_free,
        )
    };
    if ok != 0 {
        (total, total_free)
    } else {
        (0, 0)
    }
}

fn query_volume_info(wide_root: &[u16]) -> (String, String) {
    let mut vol_name = vec![0u16; 260];
    let mut fs_name = vec![0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            wide_root.as_ptr(),
            vol_name.as_mut_ptr(),
            vol_name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok != 0 {
        let label = utf16_z_to_string(&vol_name);
        let fs = utf16_z_to_string(&fs_name);
        (label, fs)
    } else {
        (String::new(), String::new())
    }
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Normalizes a Windows path for case-insensitive comparison.
pub fn normalize_win_path(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Hard safety guard: prevents any cleanup command from targeting a drive root,
/// core Windows system directory, Program Files, or user profile roots.
pub fn is_protected_path(path: &Path) -> bool {
    let norm = normalize_win_path(path);
    if norm.len() <= 3 {
        // e.g. "c:" or "c:\"
        return true;
    }

    // Strip drive prefix like "c:\"
    let rel = if norm.len() >= 3 && norm.as_bytes()[1] == b':' && norm.as_bytes()[2] == b'\\' {
        &norm[3..]
    } else {
        return true;
    };

    if rel.is_empty() {
        return true;
    }

    let protected_exact = [
        "windows",
        "windows\\system32",
        "windows\\syswow64",
        "windows\\winsxs",
        "windows\\installer",
        "windows\\servicing",
        "windows\\boot",
        "windows\\fonts",
        "windows\\drivers",
        "program files",
        "program files (x86)",
        "programdata",
        "users",
        "system volume information",
        "recovery",
        "boot",
        "perflogs",
        "$extend",
        "hiberfil.sys",
        "pagefile.sys",
        "swapfile.sys",
        "bootmgr",
    ];

    if protected_exact.iter().any(|p| rel == *p) {
        return true;
    }

    // Protect individual user profile roots (e.g. "users\mridul") and AppData roots
    let parts: Vec<&str> = rel.split('\\').collect();
    if parts.len() == 2 && parts[0] == "users" {
        return true;
    }
    if parts.len() == 3 && parts[0] == "users" && parts[2] == "appdata" {
        return true;
    }
    if parts.len() == 4
        && parts[0] == "users"
        && parts[2] == "appdata"
        && matches!(parts[3], "local" | "roaming" | "locallow")
    {
        return true;
    }
    // Protect core system subtrees
    if rel.starts_with("windows\\system32\\")
        || rel == "windows\\syswow64"
        || rel.starts_with("windows\\syswow64\\")
        || rel == "windows\\winsxs"
        || rel.starts_with("windows\\winsxs\\")
        || rel == "windows\\installer"
        || rel.starts_with("windows\\installer\\")
        || rel == "windows\\servicing"
        || rel.starts_with("windows\\servicing\\")
        || rel == "windows\\boot"
        || rel.starts_with("windows\\boot\\")
        || rel == "windows\\fonts"
        || rel.starts_with("windows\\fonts\\")
        || rel == "windows\\inf"
        || rel.starts_with("windows\\inf\\")
        || rel == "windows\\assembly"
        || rel.starts_with("windows\\assembly\\")
        || rel == "windows\\microsoft.net"
        || rel.starts_with("windows\\microsoft.net\\")
        || rel == "program files\\windowsapps"
        || rel.starts_with("program files\\windowsapps\\")
        || rel.starts_with("programdata\\microsoft\\windows defender")
        || rel.starts_with("system volume information\\")
    {
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths_are_blocked() {
        assert!(is_protected_path(Path::new("C:\\")));
        assert!(is_protected_path(Path::new("C:\\Windows")));
        assert!(is_protected_path(Path::new("c:\\windows\\system32")));
        assert!(is_protected_path(Path::new("C:\\Users\\Mridul")));
        assert!(is_protected_path(Path::new("C:\\Users\\Mridul\\AppData\\Local")));
        assert!(is_protected_path(Path::new("C:\\Windows\\WinSxS")));
        assert!(is_protected_path(Path::new("C:\\Program Files")));
        assert!(!is_protected_path(Path::new("C:\\Windows\\Temp")));
        assert!(!is_protected_path(Path::new("C:\\Users\\Mridul\\AppData\\Local\\Temp")));
        assert!(!is_protected_path(Path::new("C:\\$Recycle.Bin")));
    }
}
