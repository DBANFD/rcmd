//! Putting text on the system clipboard.

use std::io;

/// Replace the clipboard content with `text`.
#[cfg(windows)]
pub fn set_text(text: &str) -> io::Result<()> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    // SAFETY: the block is allocated with the size that is copied into it,
    // it is locked while written, and the clipboard is closed on every path.
    // Once SetClipboardData succeeds the system owns the block.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err(io::Error::last_os_error());
            }
            let block = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if block.is_null() {
                return Err(io::Error::last_os_error());
            }
            let memory = GlobalLock(block);
            if memory.is_null() {
                let err = io::Error::last_os_error();
                GlobalFree(block);
                return Err(err);
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), memory.cast::<u16>(), wide.len());
            GlobalUnlock(block);
            if SetClipboardData(CF_UNICODETEXT, block).is_null() {
                let err = io::Error::last_os_error();
                GlobalFree(block);
                return Err(err);
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

/// Read text back from the clipboard. Used by the tests.
#[cfg(windows)]
pub fn get_text() -> io::Result<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: the text on the clipboard ends with a zero, which bounds the
    // read, and the block is only read while it is locked.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let block = GetClipboardData(CF_UNICODETEXT);
        let result = if block.is_null() {
            Err(io::Error::last_os_error())
        } else {
            let memory = GlobalLock(block).cast::<u16>();
            if memory.is_null() {
                Err(io::Error::last_os_error())
            } else {
                let mut len = 0;
                while *memory.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(memory, len));
                GlobalUnlock(block);
                Ok(text)
            }
        };
        CloseClipboard();
        result
    }
}

/// Elsewhere the front end asks the terminal to do it.
#[cfg(not(windows))]
pub fn set_text(_text: &str) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no clipboard access on this system"))
}
