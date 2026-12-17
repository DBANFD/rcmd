//! Listing the shared folders of a server, so `\\server` can be browsed.
#![cfg(windows)]

use std::io;
use std::path::PathBuf;

use windows_sys::Win32::NetworkManagement::NetManagement::NetApiBufferFree;
use windows_sys::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1};

use crate::entry::Entry;

/// Ask for as much as the server will send in one answer.
const MAX_PREFERRED_LENGTH: u32 = u32::MAX;
/// The low byte of the type says what is shared; zero is a disk folder.
const TYPE_MASK: u32 = 0xFF;
const DISK: u32 = 0;

/// The folder shares on `server` as entries that can be entered. Printer
/// and other shares are left out. Shares whose name ends in `$` are the
/// hidden ones and only appear with `show_hidden`.
pub fn list(server: &str, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let wide: Vec<u16> = format!("\\\\{server}").encode_utf16().chain([0]).collect();
    let mut buffer: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total, mut resume) = (0u32, 0u32, 0u32);
    // SAFETY: the out pointers are valid for the call. On success `buffer`
    // points at `read` records, which are copied out before it is freed.
    let code = unsafe {
        NetShareEnum(wide.as_ptr(), 1, &mut buffer, MAX_PREFERRED_LENGTH, &mut read, &mut total, &mut resume)
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let mut entries = Vec::new();
    if !buffer.is_null() {
        // SAFETY: see above; each name is a zero ended wide string.
        unsafe {
            let records = std::slice::from_raw_parts(buffer.cast::<SHARE_INFO_1>(), read as usize);
            for record in records {
                if record.shi1_type & TYPE_MASK != DISK || record.shi1_netname.is_null() {
                    continue;
                }
                let mut len = 0;
                while *record.shi1_netname.add(len) != 0 {
                    len += 1;
                }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(record.shi1_netname, len));
                let hidden = name.ends_with('$');
                if hidden && !show_hidden {
                    continue;
                }
                entries.push(Entry {
                    path: PathBuf::from(format!("\\\\{server}\\{name}")),
                    name,
                    is_dir: true,
                    is_symlink: false,
                    hidden,
                    size: 0,
                    modified: None,
                });
            }
            NetApiBufferFree(buffer.cast());
        }
    }
    crate::entry::sort_entries(&mut entries, crate::entry::Sort::default());
    Ok(entries)
}
