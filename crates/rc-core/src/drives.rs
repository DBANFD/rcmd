use std::path::PathBuf;

/// Root paths the user can jump to. On Windows this is every drive letter
/// in use (asked from the system, so a dead network drive does not hang the
/// call). Elsewhere it is just the file system root.
#[cfg(windows)]
pub fn drives() -> Vec<PathBuf> {
    // SAFETY: GetLogicalDrives takes no arguments and returns a bitmask.
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| PathBuf::from(format!("{}:\\", (b'A' + bit) as char)))
        .collect()
}

#[cfg(not(windows))]
pub fn drives() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}
