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
    kept: AtomicU64,
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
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

    /// Items left alone because the target existed and the choice was skip.
    pub fn kept(&self) -> u64 {
        self.kept.load(Ordering::Relaxed)
    }

    /// Name of the file being worked on.
    pub fn current(&self) -> String {
        self.current.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// Bytes copied so far and how many there are in all. The total is
    /// zero until it has been counted, and stays zero for work that is
    /// not measured in bytes.
    pub fn bytes(&self) -> (u64, u64) {
        (self.bytes_done.load(Ordering::Relaxed), self.bytes_total.load(Ordering::Relaxed))
    }

    /// Say how many bytes the whole job has to copy.
    pub fn set_bytes_total(&self, total: u64) {
        self.bytes_total.store(total, Ordering::Relaxed);
    }

    pub(crate) fn add_bytes(&self, count: u64) {
        self.bytes_done.fetch_add(count, Ordering::Relaxed);
    }

    /// Bytes done are `base` plus `within` bytes of the current file.
    #[cfg(windows)]
    fn set_bytes(&self, base: u64, within: u64) {
        self.bytes_done.store(base + within, Ordering::Relaxed);
    }

    /// An error when a cancel was asked for, so `?` can stop a loop.
    pub fn check(&self) -> io::Result<()> {
        if self.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        Ok(())
    }

    pub(crate) fn note_file_done(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn note_kept(&self) {
        self.kept.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn note_skipped(&self) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
    }

    /// Check for a cancel and show `name` as the file being worked on.
    pub(crate) fn begin_name(&self, name: &str) -> io::Result<()> {
        self.check()?;
        if let Ok(mut current) = self.current.lock() {
            *current = name.to_string();
        }
        Ok(())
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

/// What to do when the place a copy or move is going to is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnExist {
    /// Stop with an error before anything is changed.
    #[default]
    Fail,
    /// Replace files. A folder is merged into the existing folder, and
    /// files inside it replace files of the same name.
    Overwrite,
    /// Leave the existing item alone and go on with the next one.
    Skip,
    /// Keep both by giving the new one a name like `report (2).txt`.
    KeepBoth,
}

/// How many of `sources` already have something with their name in
/// `dest_dir`. The front end uses this to decide whether to ask.
pub fn existing_targets(sources: &[PathBuf], dest_dir: &Path) -> usize {
    sources
        .iter()
        .filter_map(|src| src.file_name())
        .filter(|name| fs::symlink_metadata(dest_dir.join(name)).is_ok())
        .count()
}

/// The first free name next to `path`: `name (2).ext`, `name (3).ext`...
pub fn unique_name(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .expect("some number is always free")
}

/// Copy a file or a whole folder to `target`.
pub fn copy_to(src: &Path, target: &Path, on_exist: OnExist, control: &Control) -> io::Result<()> {
    let Some(place) = settle_target(src, target, on_exist, control)? else { return Ok(()) };
    copy_tree(src, &place.path, place.merge, control)
}

/// Move or rename. Within one drive this is a rename. Across drives, or
/// when a folder is merged into an existing one, it is a copy followed by
/// removing the source, and the source is only removed after the copy
/// finished without error.
pub fn move_to(src: &Path, target: &Path, on_exist: OnExist, control: &Control) -> io::Result<()> {
    let Some(place) = settle_target(src, target, on_exist, control)? else { return Ok(()) };
    control.begin(src)?;
    let src_is_dir = fs::symlink_metadata(src)?.is_dir();
    // A rename cannot merge two folders, so that case goes straight to copy.
    if !(place.merge && src_is_dir) {
        match fs::rename(src, &place.path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {}
            Err(err) => return Err(err),
        }
    }
    copy_tree(src, &place.path, place.merge, control)?;
    if control.skipped() > 0 {
        // Something was left out of the copy, so the source stays.
        return Err(io::Error::other(
            "copied, but links to folders were skipped, so the source was kept",
        ));
    }
    if src_is_dir {
        fs::remove_dir_all(src)
    } else {
        fs::remove_file(src)
    }
}

/// Copy several files or folders into the folder `dest_dir`. Stops at the
/// first one that fails; what was copied before it stays.
pub fn copy_many(
    sources: &[PathBuf],
    dest_dir: &Path,
    on_exist: OnExist,
    control: &Control,
) -> io::Result<()> {
    each_into(sources, dest_dir, |src, target| copy_to(src, target, on_exist, control))
}

/// Move several files or folders into the folder `dest_dir`. Stops at the
/// first one that fails; what was moved before it stays moved.
pub fn move_many(
    sources: &[PathBuf],
    dest_dir: &Path,
    on_exist: OnExist,
    control: &Control,
) -> io::Result<()> {
    each_into(sources, dest_dir, |src, target| move_to(src, target, on_exist, control))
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

/// Total size of the files under `dir`. Links to folders are not followed
/// and folders that cannot be read count as empty. Stops early, with what
/// it has so far, when `control` is cancelled.
pub fn dir_size(dir: &Path, control: &Control) -> u64 {
    let Ok(items) = fs::read_dir(dir) else { return 0 };
    let mut total = 0;
    for item in items.flatten() {
        if control.is_cancelled() {
            break;
        }
        let Ok(meta) = item.metadata() else { continue };
        if meta.is_dir() {
            if !is_link(&meta) {
                total += dir_size(&item.path(), control);
            }
        } else if !meta.is_symlink() {
            total += meta.len();
        }
    }
    total
}

/// SHA-256 of a file as lower case hex.
pub fn sha256_file(path: &Path, control: &Control) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        control.begin(path)?;
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// True when two files have the same content, byte for byte.
pub fn files_equal(a: &Path, b: &Path, control: &Control) -> io::Result<bool> {
    use std::io::Read;

    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (fs::File::open(a)?, fs::File::open(b)?);
    let mut one = vec![0u8; 256 * 1024];
    let mut two = vec![0u8; 256 * 1024];
    loop {
        control.begin(a)?;
        let read = read_full(&mut left, &mut one)?;
        let other = read_full(&mut right, &mut two)?;
        if read != other || one[..read] != two[..other] {
            return Ok(false);
        }
        if read == 0 {
            return Ok(true);
        }
    }

    /// Fill the buffer unless the file ends first.
    fn read_full(file: &mut fs::File, buffer: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buffer.len() {
            match file.read(&mut buffer[filled..])? {
                0 => break,
                read => filled += read,
            }
        }
        Ok(filled)
    }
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

/// Where an item will really be written, after the choice for an existing
/// target has been applied.
struct Place {
    path: PathBuf,
    /// True when the target exists and is being overwritten or merged into.
    merge: bool,
}

/// Check that the operation is safe and apply `on_exist`. Returns None
/// when the item is to be skipped.
fn settle_target(
    src: &Path,
    target: &Path,
    on_exist: OnExist,
    control: &Control,
) -> io::Result<Option<Place>> {
    let invalid = |text: &str| io::Error::new(io::ErrorKind::InvalidInput, text.to_string());
    let parent = target
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "destination folder does not exist"))?;
    let src_meta = fs::symlink_metadata(src)?;
    let real_src = fs::canonicalize(src)?;
    let real_parent = fs::canonicalize(parent)?;
    // A folder cannot be copied or moved into itself.
    if src_meta.is_dir() && real_parent.starts_with(&real_src) {
        return Err(invalid("the destination is inside the source folder"));
    }

    let Ok(target_meta) = fs::symlink_metadata(target) else {
        return Ok(Some(Place { path: target.to_path_buf(), merge: false }));
    };
    // From here on the target exists.
    if let Ok(real_target) = fs::canonicalize(target) {
        // Writing a file over itself would empty it.
        if real_target == real_src {
            return Err(invalid("source and destination are the same"));
        }
        if real_src.starts_with(&real_target) {
            return Err(invalid("the source is inside the item it would replace"));
        }
    }
    match on_exist {
        OnExist::Fail => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        )),
        OnExist::Skip => {
            control.kept.fetch_add(1, Ordering::Relaxed);
            Ok(None)
        }
        OnExist::KeepBoth => Ok(Some(Place { path: unique_name(target), merge: false })),
        OnExist::Overwrite if src_meta.is_dir() != target_meta.is_dir() => Err(invalid(
            "cannot replace a folder with a file, or a file with a folder",
        )),
        OnExist::Overwrite => Ok(Some(Place { path: target.to_path_buf(), merge: true })),
    }
}

/// Copy `src` to `target`. With `merge`, folders that exist are filled in
/// and files that exist are replaced; without it nothing may exist yet.
fn copy_tree(src: &Path, target: &Path, merge: bool, control: &Control) -> io::Result<()> {
    control.begin(src)?;
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        if is_link(&meta) {
            // A junction or other link to a folder. Following it could loop
            // for ever, so it is left out and counted.
            control.skipped.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        if !(merge && target.is_dir()) {
            fs::create_dir(target)?;
        }
        for item in fs::read_dir(src)? {
            let item = item?;
            copy_tree(&item.path(), &target.join(item.file_name()), merge, control)?;
        }
        return Ok(());
    }
    if meta.is_symlink() && fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false) {
        control.skipped.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    if !merge && fs::symlink_metadata(target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", target.display()),
        ));
    }
    copy_file(src, target, merge, control)?;
    control.files_done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// The size of everything `sources` will copy, for the progress bar.
/// Links to folders are not counted, as they are not copied.
pub fn total_size(sources: &[PathBuf], control: &Control) -> u64 {
    sources
        .iter()
        .map(|source| match fs::symlink_metadata(source) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => dir_size(source, control),
            Ok(meta) if meta.is_dir() => 0,
            Ok(_) => fs::metadata(source).map(|m| m.len()).unwrap_or(0),
            Err(_) => 0,
        })
        .sum()
}

/// Copy one file with Windows' own copy, which keeps times, attributes and
/// alternate data streams, reports progress while it runs, and can be
/// cancelled in the middle of a large file.
#[cfg(windows)]
fn copy_file(src: &Path, target: &Path, merge: bool, control: &Control) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::CopyFileExW;

    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;
    const COPY_FILE_FAIL_IF_EXISTS: u32 = 1;
    const ERROR_REQUEST_ABORTED: i32 = 1235;

    struct State<'a> {
        control: &'a Control,
        /// Bytes that were done before this file started.
        base: u64,
    }

    unsafe extern "system" fn progress(
        _total: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: u32,
        _source: *mut c_void,
        _destination: *mut c_void,
        data: *const c_void,
    ) -> u32 {
        // SAFETY: `data` is the `State` passed to CopyFileExW below, which
        // outlives the call.
        let state = unsafe { &*data.cast::<State>() };
        state.control.set_bytes(state.base, transferred.max(0) as u64);
        if state.control.is_cancelled() {
            PROGRESS_CANCEL
        } else {
            PROGRESS_CONTINUE
        }
    }

    // The long form of the paths, so names beyond 260 characters work.
    let from = fs::canonicalize(src)?;
    let to = match (target.parent(), target.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent)?.join(name),
        _ => target.to_path_buf(),
    };
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(&from), wide(&to));
    let state = State { control, base: control.bytes().0 };
    let size = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    // SAFETY: both paths are zero ended, and `state` lives until the call
    // returns, which is the only time the callback runs.
    let ok = unsafe {
        CopyFileExW(
            from.as_ptr(),
            to.as_ptr(),
            Some(progress),
            (&state as *const State).cast(),
            std::ptr::null_mut(),
            if merge { 0 } else { COPY_FILE_FAIL_IF_EXISTS },
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        // Windows removes the part it had written when a copy is cancelled.
        return Err(if err.raw_os_error() == Some(ERROR_REQUEST_ABORTED) {
            io::Error::new(io::ErrorKind::Interrupted, "cancelled")
        } else {
            err
        });
    }
    control.set_bytes(state.base, size);
    Ok(())
}

/// Copy one file in pieces, so progress shows and a cancel takes effect in
/// the middle of a large file. Permissions and the modified time are
/// carried over. A cancelled copy removes the part it had written.
#[cfg(not(windows))]
fn copy_file(src: &Path, target: &Path, _merge: bool, control: &Control) -> io::Result<()> {
    use std::io::{Read, Write};

    let mut from = fs::File::open(src)?;
    let meta = from.metadata()?;
    let mut to = fs::File::create(target)?;
    let mut buffer = vec![0u8; 1024 * 1024];
    let result = (|| -> io::Result<()> {
        loop {
            control.check()?;
            let read = from.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            to.write_all(&buffer[..read])?;
            control.add_bytes(read as u64);
        }
        to.flush()?;
        to.set_permissions(meta.permissions())?;
        if let Ok(modified) = meta.modified() {
            to.set_modified(modified)?;
        }
        Ok(())
    })();
    if result.is_err() {
        drop(to);
        let _ = fs::remove_file(target);
    }
    result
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
        copy_to(&root.join("src"), &target, OnExist::Fail, &control).unwrap();
        assert_eq!(fs::read(root.join("dest/src/sub/b.txt")).unwrap(), b"bb");
        assert_eq!(control.files_done(), 2);
        assert!(root.join("src/a.txt").exists());

        let again = copy_to(&root.join("src"), &target, OnExist::Fail, &control).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_to_copy_a_folder_into_itself() {
        let root = scratch("self");
        let err = copy_to(&root.join("src"), &root.join("src/sub/src"), OnExist::Fail, &Control::default())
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
        move_to(&file, &renamed, OnExist::Fail, &control).unwrap();
        assert!(!file.exists());
        assert!(root.join("src/renamed.txt").exists());

        let into = resolve_target(&renamed, root.join("dest").to_str().unwrap(), &root.join("src"));
        assert_eq!(into, root.join("dest/renamed.txt"));
        move_to(&renamed, &into, OnExist::Fail, &control).unwrap();
        assert_eq!(fs::read(&into).unwrap(), b"a");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancel_stops_before_anything_is_written() {
        let root = scratch("cancel");
        let control = Control::default();
        control.cancel();
        let err = copy_to(&root.join("src"), &root.join("dest/src"), OnExist::Fail, &control).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!root.join("dest/src").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn several_items_go_into_a_folder_and_stop_at_the_first_clash() {
        let root = scratch("many");
        let control = Control::default();
        let sources = [root.join("src/a.txt"), root.join("src/sub")];
        copy_many(&sources, &root.join("dest"), OnExist::Fail, &control).unwrap();
        assert!(root.join("dest/a.txt").exists());
        assert!(root.join("dest/sub/b.txt").exists());

        // a.txt is already there, so the move stops before touching anything.
        let err = move_many(&sources, &root.join("dest"), OnExist::Fail, &control).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(err.to_string().contains("0 of 2 done"));
        assert!(root.join("src/a.txt").exists());

        fs::remove_dir_all(root.join("dest")).unwrap();
        fs::create_dir(root.join("dest")).unwrap();
        move_many(&sources, &root.join("dest"), OnExist::Fail, &control).unwrap();
        assert!(!root.join("src/a.txt").exists());
        assert!(root.join("dest/sub/b.txt").exists());

        let missing = copy_many(&sources, &root.join("nowhere"), OnExist::Fail, &control).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn existing_targets_follow_the_chosen_policy() {
        let root = scratch("exist");
        let control = Control::default();
        let src = root.join("src");
        let dest = root.join("dest");
        // dest already has src/a.txt with other content, and an extra file.
        fs::create_dir_all(dest.join("src")).unwrap();
        fs::write(dest.join("src/a.txt"), b"OLD").unwrap();
        fs::write(dest.join("src/only-here.txt"), b"keep").unwrap();
        assert_eq!(existing_targets(std::slice::from_ref(&src), &dest), 1);

        // Skip leaves everything as it was.
        copy_to(&src, &dest.join("src"), OnExist::Skip, &control).unwrap();
        assert_eq!(control.kept(), 1);
        assert_eq!(fs::read(dest.join("src/a.txt")).unwrap(), b"OLD");
        assert!(!dest.join("src/sub").exists());

        // Keep both writes a numbered copy next to it.
        copy_to(&src, &dest.join("src"), OnExist::KeepBoth, &control).unwrap();
        assert_eq!(fs::read(dest.join("src (2)/sub/b.txt")).unwrap(), b"bb");
        assert_eq!(unique_name(&dest.join("src")), dest.join("src (3)"));
        assert_eq!(unique_name(&src.join("a.txt")), src.join("a (2).txt"));

        // Overwrite merges the folder and replaces the file inside it.
        copy_to(&src, &dest.join("src"), OnExist::Overwrite, &control).unwrap();
        assert_eq!(fs::read(dest.join("src/a.txt")).unwrap(), b"a");
        assert_eq!(fs::read(dest.join("src/sub/b.txt")).unwrap(), b"bb");
        assert_eq!(fs::read(dest.join("src/only-here.txt")).unwrap(), b"keep");

        // A move with overwrite merges too, then removes the source.
        fs::write(src.join("a.txt"), b"NEW").unwrap();
        move_to(&src, &dest.join("src"), OnExist::Overwrite, &control).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(dest.join("src/a.txt")).unwrap(), b"NEW");
        assert_eq!(fs::read(dest.join("src/only-here.txt")).unwrap(), b"keep");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn overwrite_never_writes_a_file_over_itself() {
        let root = scratch("same");
        let control = Control::default();
        let file = root.join("src/a.txt");
        for policy in [OnExist::Overwrite, OnExist::Fail, OnExist::KeepBoth, OnExist::Skip] {
            let err = copy_to(&file, &file, policy, &control).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{policy:?}");
            assert_eq!(fs::read(&file).unwrap(), b"a", "{policy:?}");
        }
        assert!(move_to(&file, &file, OnExist::Overwrite, &control).is_err());

        // A file may not replace a folder, and a folder may not land on
        // something that contains it.
        fs::write(root.join("dest/sub"), b"file").unwrap();
        let clash = copy_to(&root.join("src/sub"), &root.join("dest/sub"), OnExist::Overwrite, &control);
        assert_eq!(clash.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        fs::create_dir_all(root.join("src/sub/src")).unwrap();
        let inside = copy_to(&root.join("src/sub/src"), &root.join("src"), OnExist::Overwrite, &control);
        assert_eq!(inside.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sizes_hashes_and_comparison() {
        let root = scratch("facts");
        let control = Control::default();
        assert_eq!(dir_size(&root.join("src"), &control), 3);
        assert_eq!(dir_size(&root.join("nowhere"), &control), 0);

        fs::write(root.join("abc.txt"), b"abc").unwrap();
        assert_eq!(
            sha256_file(&root.join("abc.txt"), &control).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let big = vec![7u8; 600_000];
        fs::write(root.join("one.bin"), &big).unwrap();
        fs::write(root.join("two.bin"), &big).unwrap();
        let mut changed = big.clone();
        changed[599_999] = 8;
        fs::write(root.join("three.bin"), &changed).unwrap();
        assert!(files_equal(&root.join("one.bin"), &root.join("two.bin"), &control).unwrap());
        assert!(!files_equal(&root.join("one.bin"), &root.join("three.bin"), &control).unwrap());
        assert!(!files_equal(&root.join("one.bin"), &root.join("abc.txt"), &control).unwrap());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn copy_counts_bytes_and_a_cancel_leaves_no_half_file() {
        let root = scratch("bytes");
        fs::write(root.join("src/big.bin"), vec![3u8; 3_000_000]).unwrap();
        let sources = [root.join("src")];
        let control = Control::default();
        let total = total_size(&sources, &control);
        assert_eq!(total, 3_000_003);
        control.set_bytes_total(total);
        assert_eq!(control.bytes(), (0, total));

        copy_to(&root.join("src"), &root.join("dest/src"), OnExist::Fail, &control).unwrap();
        assert_eq!(control.bytes(), (total, total));
        assert_eq!(fs::metadata(root.join("dest/src/big.bin")).unwrap().len(), 3_000_000);
        // The copy keeps the modified time of the original.
        let time = |path: PathBuf| fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(time(root.join("dest/src/big.bin")), time(root.join("src/big.bin")));

        // Cancelled before the first byte: an error, and nothing left behind.
        let stopped = Control::default();
        stopped.cancel();
        let err = copy_file(&root.join("src/big.bin"), &root.join("dest/half.bin"), false, &stopped);
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!root.join("dest/half.bin").exists());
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
