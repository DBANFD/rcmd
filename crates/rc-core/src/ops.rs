//! File operations: copy, move, new folder, delete to the recycle bin.
//!
//! Nothing here overwrites an existing file. When the target already exists
//! the operation stops with an error before it changes anything.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Shared between the worker thread doing an operation and the front end
/// showing its progress. The front end may ask for a cancel at any time.
#[derive(Debug, Default)]
pub struct Control {
    cancel: AtomicBool,
    files_done: AtomicU64,
    skipped: AtomicU64,
    current: Mutex<String>,
}

impl Control {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Files copied so far.
    pub fn files_done(&self) -> u64 {
        self.files_done.load(Ordering::Relaxed)
    }

    /// Links to folders that were left out of a copy.
    pub fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Relaxed)
    }

    /// Name of the file being worked on.
    pub fn current(&self) -> String {
        self.current.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn begin(&self, path: &Path) -> io::Result<()> {
        if self.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if let Ok(mut current) = self.current.lock() {
            *current = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        Ok(())
    }
}

/// Turn what the user typed in a copy or move dialog into the final path.
///
/// A relative path is taken from `base` (the folder the source is in). When
/// the result is an existing folder the source keeps its name inside it,
/// otherwise the typed path is the new name.
pub fn resolve_target(src: &Path, input: &str, base: &Path) -> PathBuf {
    let typed = Path::new(input.trim());
    let path = if typed.is_absolute() { typed.to_path_buf() } else { base.join(typed) };
    match src.file_name() {
        Some(name) if path.is_dir() => path.join(name),
        _ => path,
    }
}

/// Copy a file or a whole folder to `target`, which must not exist yet.
pub fn copy_to(src: &Path, target: &Path, control: &Control) -> io::Result<()> {
    check_target(src, target)?;
    copy_tree(src, target, control)
}

/// Move or rename. Within one drive this is a rename. Across drives it is
/// a copy followed by removing the source, and the source is only removed
/// after the copy finished without error.
pub fn move_to(src: &Path, target: &Path, control: &Control) -> io::Result<()> {
    check_target(src, target)?;
    control.begin(src)?;
    match fs::rename(src, target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            copy_tree(src, target, control)?;
            if control.skipped() > 0 {
                // Something was left out of the copy, so the source stays.
                return Err(io::Error::other(
                    "copied, but links to folders were skipped, so the source was kept",
                ));
            }
            if fs::symlink_metadata(src)?.is_dir() {
                fs::remove_dir_all(src)
            } else {
                fs::remove_file(src)
            }
        }
        Err(err) => Err(err),
    }
}

/// Copy several files or folders into the folder `dest_dir`. Stops at the
/// first one that fails; what was copied before it stays.
pub fn copy_many(sources: &[PathBuf], dest_dir: &Path, control: &Control) -> io::Result<()> {
    each_into(sources, dest_dir, |src, target| copy_to(src, target, control))
}

/// Move several files or folders into the folder `dest_dir`. Stops at the
/// first one that fails; what was moved before it stays moved.
pub fn move_many(sources: &[PathBuf], dest_dir: &Path, control: &Control) -> io::Result<()> {
    each_into(sources, dest_dir, |src, target| move_to(src, target, control))
}

fn each_into(
    sources: &[PathBuf],
    dest_dir: &Path,
    mut work: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    if !dest_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "with several items the destination must be an existing folder",
        ));
    }
    for (done, src) in sources.iter().enumerate() {
        let name = src
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no name"))?;
        work(src, &dest_dir.join(name)).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "{}: {err} ({done} of {} done)",
                    name.to_string_lossy(),
                    sources.len()
                ),
            )
        })?;
    }
    Ok(())
}

/// Create a folder called `name` in `parent`. Fails when it already exists.
pub fn make_dir(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no name given"));
    }
    let path = parent.join(name);
    fs::create_dir(&path)?;
    Ok(path)
}

/// Move files and folders to the Windows recycle bin, as one shell
/// operation (one entry to undo).
///
/// When an item cannot go to the recycle bin (too large, or on a drive
/// that has none, such as a network share) Windows shows its own warning
/// before it deletes for good, so nothing is destroyed without a prompt.
#[cfg(windows)]
pub fn delete_to_trash(paths: &[PathBuf]) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };

    if paths.is_empty() {
        return Ok(());
    }
    // The shell wants the paths one after another, each ended by a zero
    // character, and one more zero after the last.
    let mut from: Vec<u16> = Vec::new();
    for path in paths {
        if !path.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "delete needs a full path"));
        }
        from.extend(path.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);

    // SAFETY: an all zero SHFILEOPSTRUCTW is a valid starting value, and
    // `from` outlives the call.
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags =
        (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI) as u16;
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(io::Error::other(format!("the shell could not delete it (code {code:#x})")));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    Ok(())
}

/// Only Windows has a recycle bin implementation so far.
#[cfg(not(windows))]
pub fn delete_to_trash(_paths: &[PathBuf]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "delete to the recycle bin is only built for Windows",
    ))
}

/// Open a file with the program Windows has registered for it, the same
/// as a double click in Explorer.
#[cfg(windows)]
pub fn open_default(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    const SW_SHOWNORMAL: i32 = 1;
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let file = wide(path.as_os_str());
    let verb = wide(std::ffi::OsStr::new("open"));
    // Start the program in the file's own folder.
    let dir = path.parent().map(|p| wide(p.as_os_str()));
    let dir_ptr = dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr());

    // SAFETY: every pointer is a zero ended wide string that outlives the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            dir_ptr,
            SW_SHOWNORMAL,
        )
    };
    // The shell reports success as any value above 32.
    let code = result as usize;
    if code > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!("Windows could not open it (code {code})")))
    }
}

/// Elsewhere, hand the file to the desktop's opener.
#[cfg(not(windows))]
pub fn open_default(path: &Path) -> io::Result<()> {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

fn check_target(src: &Path, target: &Path) -> io::Result<()> {
    if fs::symlink_metadata(target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    let parent = target
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "destination folder does not exist"))?;
    // A folder cannot be copied or moved into itself.
    if let (Ok(src), Ok(parent)) = (fs::canonicalize(src), fs::canonicalize(parent)) {
        if src.is_dir() && parent.starts_with(&src) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the destination is inside the source folder",
            ));
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, target: &Path, control: &Control) -> io::Result<()> {
    control.begin(src)?;
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        if is_link(&meta) {
            // A junction or other link to a folder. Following it could loop
            // for ever, so it is left out and counted.
            control.skipped.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        fs::create_dir(target)?;
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_tree(&item.path(), &target.join(item.file_name()), control)?;
        }
        return Ok(());
    }
    if meta.is_symlink() && fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false) {
        control.skipped.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    fs::copy(src, target)?;
    control.files_done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(windows)]
fn is_link(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &fs::Metadata) -> bool {
    meta.is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rc-ops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::write(root.join("src/a.txt"), b"a").unwrap();
        fs::write(root.join("src/sub/b.txt"), b"bb").unwrap();
        root
    }

    #[test]
    fn copies_a_folder_and_refuses_to_overwrite() {
        let root = scratch("copy");
        let control = Control::default();
        let target = resolve_target(&root.join("src"), "../dest", &root.join("src"));
        assert_eq!(target, root.join("src/../dest/src"));
        copy_to(&root.join("src"), &target, &control).unwrap();
        assert_eq!(fs::read(root.join("dest/src/sub/b.txt")).unwrap(), b"bb");
        assert_eq!(control.files_done(), 2);
        assert!(root.join("src/a.txt").exists());

        let again = copy_to(&root.join("src"), &target, &control).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_to_copy_a_folder_into_itself() {
        let root = scratch("self");
        let err = copy_to(&root.join("src"), &root.join("src/sub/src"), &Control::default())
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!root.join("src/sub/src").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn typed_name_renames_and_existing_folder_keeps_the_name() {
        let root = scratch("move");
        let control = Control::default();
        let file = root.join("src/a.txt");
        let renamed = resolve_target(&file, "renamed.txt", &root.join("src"));
        move_to(&file, &renamed, &control).unwrap();
        assert!(!file.exists());
        assert!(root.join("src/renamed.txt").exists());

        let into = resolve_target(&renamed, root.join("dest").to_str().unwrap(), &root.join("src"));
        assert_eq!(into, root.join("dest/renamed.txt"));
        move_to(&renamed, &into, &control).unwrap();
        assert_eq!(fs::read(&into).unwrap(), b"a");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancel_stops_before_anything_is_written() {
        let root = scratch("cancel");
        let control = Control::default();
        control.cancel();
        let err = copy_to(&root.join("src"), &root.join("dest/src"), &control).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!root.join("dest/src").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn several_items_go_into_a_folder_and_stop_at_the_first_clash() {
        let root = scratch("many");
        let control = Control::default();
        let sources = [root.join("src/a.txt"), root.join("src/sub")];
        copy_many(&sources, &root.join("dest"), &control).unwrap();
        assert!(root.join("dest/a.txt").exists());
        assert!(root.join("dest/sub/b.txt").exists());

        // a.txt is already there, so the move stops before touching anything.
        let err = move_many(&sources, &root.join("dest"), &control).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(err.to_string().contains("0 of 2 done"));
        assert!(root.join("src/a.txt").exists());

        fs::remove_dir_all(root.join("dest")).unwrap();
        fs::create_dir(root.join("dest")).unwrap();
        move_many(&sources, &root.join("dest"), &control).unwrap();
        assert!(!root.join("src/a.txt").exists());
        assert!(root.join("dest/sub/b.txt").exists());

        let missing = copy_many(&sources, &root.join("nowhere"), &control).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn make_dir_fails_when_the_folder_exists() {
        let root = scratch("mkdir");
        assert_eq!(make_dir(&root, " new ").unwrap(), root.join("new"));
        assert!(make_dir(&root, "new").is_err());
        assert!(make_dir(&root, "  ").is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
