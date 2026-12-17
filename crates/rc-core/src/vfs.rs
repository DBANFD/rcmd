//! One way of talking to any place that holds files: this computer, or a
//! server. Copy, move and delete between two places are written once here
//! on top of that.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::location::{join_remote, local_user, Location};
use crate::ops::{Control, OnExist};

/// One name in a folder, as a file system reports it.
#[derive(Debug, Clone)]
pub struct Listed {
    pub name: String,
    pub is_dir: bool,
    /// A link, which a recursive copy or delete does not walk into.
    pub is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// An open file being read. `finish` reports whether the place agrees the
/// whole file was sent, which for FTP is only known at the end.
pub trait Source: Read + Send {
    fn finish(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

/// An open file being written. `finish` must be called; it flushes and
/// reports whether the place accepted the whole file.
pub trait Sink: Write + Send {
    fn finish(self: Box<Self>) -> io::Result<()>;
}

impl Source for std::fs::File {}

impl Sink for std::fs::File {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.flush()
    }
}

/// A place that holds files. Paths are text in the form that place uses.
pub trait Fs: Send + Sync {
    fn list(&self, dir: &str) -> io::Result<Vec<Listed>>;
    /// None when nothing is at `path`.
    fn stat(&self, path: &str) -> io::Result<Option<Listed>>;
    fn read(&self, path: &str) -> io::Result<Box<dyn Source>>;
    /// Create the file, or empty it when it exists.
    fn write(&self, path: &str) -> io::Result<Box<dyn Sink>>;
    /// The folder a visit starts in when the address names none.
    fn home(&self) -> io::Result<String> {
        Ok("/".into())
    }
    /// True when the place can only move one file at a time, so it cannot
    /// read one of its files while writing another.
    fn one_stream(&self) -> bool {
        false
    }
    fn mkdir(&self, path: &str) -> io::Result<()>;
    fn remove_file(&self, path: &str) -> io::Result<()>;
    /// Remove a folder that is already empty.
    fn remove_dir(&self, path: &str) -> io::Result<()>;
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    fn join(&self, dir: &str, name: &str) -> String {
        join_remote(dir, name)
    }
    /// True when both are the same place, so a rename between them works
    /// and a path means the same thing on both.
    fn same_place(&self, other: &dyn Fs) -> bool;
    /// Something that tells places apart, for `same_place`.
    fn identity(&self) -> String;
}

/// The disks of this computer.
pub struct LocalFs;

impl Fs for LocalFs {
    fn list(&self, dir: &str) -> io::Result<Vec<Listed>> {
        let entries = crate::entry::read_dir(Path::new(dir), true)?;
        Ok(entries
            .into_iter()
            .map(|e| Listed {
                name: e.name,
                is_dir: e.is_dir,
                is_link: e.is_symlink,
                size: e.size,
                modified: e.modified,
            })
            .collect())
    }

    fn stat(&self, path: &str) -> io::Result<Option<Listed>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(Listed {
                name: String::new(),
                is_dir: meta.is_dir(),
                is_link: meta.is_symlink(),
                size: meta.len(),
                modified: meta.modified().ok(),
            })),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn read(&self, path: &str) -> io::Result<Box<dyn Source>> {
        Ok(Box::new(std::fs::File::open(path)?))
    }

    fn write(&self, path: &str) -> io::Result<Box<dyn Sink>> {
        Ok(Box::new(std::fs::File::create(path)?))
    }

    fn mkdir(&self, path: &str) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        std::fs::remove_dir(path)
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn join(&self, dir: &str, name: &str) -> String {
        Path::new(dir).join(name).to_string_lossy().into_owned()
    }

    fn same_place(&self, other: &dyn Fs) -> bool {
        other.identity() == self.identity()
    }

    fn identity(&self) -> String {
        "local".into()
    }
}

/// A file or folder at a place.
pub struct At<'a> {
    pub fs: &'a dyn Fs,
    pub path: &'a str,
}

fn name_of(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

fn already_exists(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, format!("{path} already exists"))
}

/// Copy each of `sources` into the folder `dest_dir`, keeping their names.
///
/// With `OnExist::Fail` every target is checked first, so when something
/// is in the way nothing at all is written and the caller can ask what to
/// do. Links to folders are skipped and counted.
pub fn copy_into(
    src: &dyn Fs,
    sources: &[String],
    dest: At,
    on_exist: OnExist,
    control: &Control,
) -> io::Result<()> {
    match dest.fs.stat(dest.path)? {
        Some(found) if found.is_dir => {}
        _ => return Err(io::Error::new(io::ErrorKind::NotFound, "the destination folder does not exist")),
    }
    let targets: Vec<String> =
        sources.iter().map(|source| dest.fs.join(dest.path, name_of(source))).collect();
    if on_exist == OnExist::Fail {
        for target in &targets {
            if dest.fs.stat(target)?.is_some() {
                return Err(already_exists(target));
            }
        }
    }
    for (source, target) in sources.iter().zip(&targets) {
        copy_one(At { fs: src, path: source }, At { fs: dest.fs, path: target }, on_exist, control)?;
    }
    Ok(())
}

/// Copy one file or folder to exactly `to`.
pub fn copy_one(from: At, to: At, on_exist: OnExist, control: &Control) -> io::Result<()> {
    let invalid = |text: &str| io::Error::new(io::ErrorKind::InvalidInput, text.to_string());
    let source = from
        .fs
        .stat(from.path)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{} is gone", from.path)))?;
    if from.fs.same_place(to.fs) {
        if from.fs.one_stream() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "an FTP server cannot copy between two of its own folders; move works, or copy by way of this computer",
            ));
        }
        if from.path == to.path {
            return Err(invalid("source and destination are the same"));
        }
        let inside = format!("{}/", from.path.trim_end_matches(['/', '\\']).replace('\\', "/"));
        if source.is_dir && to.path.replace('\\', "/").starts_with(&inside) {
            return Err(invalid("the destination is inside the source folder"));
        }
    }
    let mut target = to.path.to_string();
    let mut merge = false;
    if let Some(existing) = to.fs.stat(&target)? {
        match on_exist {
            OnExist::Fail => return Err(already_exists(&target)),
            OnExist::Skip => {
                control.note_kept();
                return Ok(());
            }
            OnExist::KeepBoth => target = free_name(to.fs, &target)?,
            OnExist::Overwrite if existing.is_dir != source.is_dir => {
                return Err(invalid("cannot replace a folder with a file, or a file with a folder"));
            }
            OnExist::Overwrite => merge = true,
        }
    }
    copy_tree(from, &source, At { fs: to.fs, path: &target }, merge, control)
}

/// `name (2).ext`, `name (3).ext`... the first that is free at that place.
fn free_name(fs: &dyn Fs, path: &str) -> io::Result<String> {
    let cut = path.len() - name_of(path).len();
    let (dir, name) = path.split_at(cut);
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    for number in 2..10_000 {
        let candidate = format!("{dir}{stem} ({number}){ext}");
        if fs.stat(&candidate)?.is_none() {
            return Ok(candidate);
        }
    }
    Err(io::Error::other("no free name found"))
}

fn copy_tree(from: At, source: &Listed, to: At, merge: bool, control: &Control) -> io::Result<()> {
    control.begin_name(name_of(from.path))?;
    if source.is_link && source.is_dir {
        control.note_skipped();
        return Ok(());
    }
    if source.is_dir {
        let exists = merge && to.fs.stat(to.path)?.is_some_and(|found| found.is_dir);
        if !exists {
            to.fs.mkdir(to.path)?;
        }
        for item in from.fs.list(from.path)? {
            let next_from = from.fs.join(from.path, &item.name);
            let next_to = to.fs.join(to.path, &item.name);
            copy_tree(
                At { fs: from.fs, path: &next_from },
                &item,
                At { fs: to.fs, path: &next_to },
                merge,
                control,
            )?;
        }
        return Ok(());
    }
    if !merge && to.fs.stat(to.path)?.is_some() {
        return Err(already_exists(to.path));
    }
    let mut reader = from.fs.read(from.path)?;
    let mut writer = to.fs.write(to.path)?;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        control.check()?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        control.add_bytes(read as u64);
    }
    // Both ends confirm, so a transfer cut short is an error, not a
    // short file.
    reader.finish()?;
    writer.finish()?;
    control.note_file_done();
    Ok(())
}

/// Delete a file, or a folder with everything in it. For good: remote
/// places have no recycle bin. Links are removed, never followed.
pub fn remove(at: At, control: &Control) -> io::Result<()> {
    control.begin_name(name_of(at.path))?;
    let Some(found) = at.fs.stat(at.path)? else { return Ok(()) };
    if !found.is_dir || found.is_link {
        return at.fs.remove_file(at.path);
    }
    for item in at.fs.list(at.path)? {
        let child = at.fs.join(at.path, &item.name);
        if item.is_dir && !item.is_link {
            remove(At { fs: at.fs, path: &child }, control)?;
        } else {
            control.begin_name(&item.name)?;
            at.fs.remove_file(&child)?;
        }
    }
    at.fs.remove_dir(at.path)
}

/// Move each of `sources` into `dest_dir`. On the same server this is a
/// rename. Otherwise it is a copy followed by deleting the source, and the
/// source is only deleted when the whole copy went through with nothing
/// skipped or left alone.
pub fn move_into(
    src: &dyn Fs,
    sources: &[String],
    dest: At,
    on_exist: OnExist,
    control: &Control,
) -> io::Result<()> {
    if src.same_place(dest.fs) && on_exist == OnExist::Fail {
        let targets: Vec<String> =
            sources.iter().map(|source| dest.fs.join(dest.path, name_of(source))).collect();
        for target in &targets {
            if dest.fs.stat(target)?.is_some() {
                return Err(already_exists(target));
            }
        }
        for (source, target) in sources.iter().zip(&targets) {
            control.begin_name(name_of(source))?;
            src.rename(source, target)?;
        }
        return Ok(());
    }
    let before = (control.skipped(), control.kept());
    copy_into(src, sources, At { fs: dest.fs, path: dest.path }, on_exist, control)?;
    if (control.skipped(), control.kept()) != before {
        return Err(io::Error::other("copied, but some items were skipped, so the sources were kept"));
    }
    for source in sources {
        remove(At { fs: src, path: source }, control)?;
    }
    Ok(())
}

/// The file system behind a pane path, and the path in that system's own
/// form. A server has to be signed in to already.
pub fn open(path: &Path) -> io::Result<(Arc<dyn Fs>, String)> {
    match Location::parse(path, &local_user()) {
        Some(Location::Local(local)) => Ok((Arc::new(LocalFs), local.to_string_lossy().into_owned())),
        Some(Location::Remote { key, path }) => {
            let fs = crate::remote::connected(&key).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotConnected,
                    format!("not connected to {}; open it in a pane first", key.url()),
                )
            })?;
            let path = if path.is_empty() { fs.home()? } else { path };
            Ok((fs, path))
        }
        None => Err(io::Error::new(io::ErrorKind::InvalidInput, "not a valid server address")),
    }
}

/// The size of everything under `path`, for the progress bar. Links to
/// folders are not counted, as they are not copied.
pub fn tree_size(fs: &dyn Fs, path: &str, control: &Control) -> u64 {
    let Ok(Some(found)) = fs.stat(path) else { return 0 };
    if !found.is_dir {
        return found.size;
    }
    if found.is_link {
        return 0;
    }
    walk_size(fs, path, control)
}

fn walk_size(fs: &dyn Fs, dir: &str, control: &Control) -> u64 {
    let Ok(items) = fs.list(dir) else { return 0 };
    let mut total = 0;
    for item in items {
        if control.is_cancelled() {
            break;
        }
        if !item.is_dir {
            total += item.size;
        } else if !item.is_link {
            total += walk_size(fs, &fs.join(dir, &item.name), control);
        }
    }
    total
}

/// Copy or move pane entries into the folder `dest`, where either side
/// may be on a server. All sources come from one pane, so one place.
pub fn transfer(
    sources: &[PathBuf],
    dest: &Path,
    moving: bool,
    on_exist: OnExist,
    control: &Control,
) -> io::Result<()> {
    let Some(first) = sources.first() else { return Ok(()) };
    let (src_fs, _) = open(first)?;
    let (dest_fs, dest_path) = open(dest)?;
    let paths = sources.iter().map(|source| open(source).map(|(_, path)| path)).collect::<io::Result<Vec<_>>>()?;
    let dest = At { fs: dest_fs.as_ref(), path: &dest_path };
    // Count first, so the progress bar has something to measure against.
    // A move within one server is a rename and copies nothing.
    if !(moving && src_fs.same_place(dest_fs.as_ref())) {
        control.set_bytes_total(paths.iter().map(|path| tree_size(src_fs.as_ref(), path, control)).sum());
    }
    if moving {
        move_into(src_fs.as_ref(), &paths, dest, on_exist, control)
    } else {
        copy_into(src_fs.as_ref(), &paths, dest, on_exist, control)
    }
}

/// Give `source` a new name in the folder it is in. Refuses when the
/// name is taken.
pub fn rename_in_place(source: &Path, new_name: &str) -> io::Result<()> {
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name.contains(['/', '\\']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a new name cannot contain a slash"));
    }
    let (fs, from) = open(source)?;
    let cut = from.len() - name_of(&from).len();
    let to = format!("{}{new_name}", &from[..cut]);
    if fs.stat(&to)?.is_some() {
        return Err(already_exists(&to));
    }
    fs.rename(&from, &to)
}

/// Delete pane entries for good, folders with everything in them.
pub fn remove_paths(paths: &[PathBuf], control: &Control) -> io::Result<()> {
    for path in paths {
        let (fs, path) = open(path)?;
        remove(At { fs: fs.as_ref(), path: &path }, control)?;
    }
    Ok(())
}

/// Create the folder `name` inside the pane folder `parent`.
pub fn make_dir(parent: &Path, name: &str) -> io::Result<()> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a usable folder name"));
    }
    let (fs, parent) = open(parent)?;
    fs.mkdir(&fs.join(&parent, name))
}

/// The first `cap` bytes of a file and its full size, for the viewer.
pub fn read_start(path: &Path, cap: usize) -> io::Result<(Vec<u8>, u64)> {
    let (fs, path) = open(path)?;
    let total = fs.stat(&path)?.map_or(0, |found| found.size);
    let mut bytes = Vec::new();
    let mut reader = fs.read(&path)?;
    (&mut reader).take(cap as u64).read_to_end(&mut bytes)?;
    // Only a file that was read to its end can be confirmed; a larger
    // one is simply dropped part way.
    if (bytes.len() as u64) >= total {
        reader.finish()?;
    }
    Ok((bytes, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rc-vfs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::write(root.join("src/a.txt"), b"a").unwrap();
        fs::write(root.join("src/sub/b.txt"), b"bb").unwrap();
        root
    }

    fn text(path: PathBuf) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn copies_trees_and_asks_before_anything_is_written() {
        let root = scratch("copy");
        let control = Control::default();
        let sources = [text(root.join("src/a.txt")), text(root.join("src/sub"))];
        let dest = text(root.join("dest"));
        let into = || At { fs: &LocalFs, path: &dest };

        copy_into(&LocalFs, &sources, into(), OnExist::Fail, &control).unwrap();
        assert_eq!(fs::read(root.join("dest/sub/b.txt")).unwrap(), b"bb");
        assert_eq!(control.files_done(), 2);

        // Second time: a.txt is in the way, so not even sub is touched.
        fs::remove_dir_all(root.join("dest/sub")).unwrap();
        let err = copy_into(&LocalFs, &sources, into(), OnExist::Fail, &control).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(!root.join("dest/sub").exists());

        copy_into(&LocalFs, &sources, into(), OnExist::Skip, &control).unwrap();
        assert_eq!(control.kept(), 1);
        assert!(root.join("dest/sub/b.txt").exists());

        copy_into(&LocalFs, &sources, into(), OnExist::KeepBoth, &control).unwrap();
        assert!(root.join("dest/a (2).txt").exists());
        assert!(root.join("dest/sub (2)/b.txt").exists());

        fs::write(root.join("src/a.txt"), b"NEW").unwrap();
        copy_into(&LocalFs, &sources, into(), OnExist::Overwrite, &control).unwrap();
        assert_eq!(fs::read(root.join("dest/a.txt")).unwrap(), b"NEW");

        let missing = text(root.join("nowhere"));
        let err = copy_into(&LocalFs, &sources, At { fs: &LocalFs, path: &missing }, OnExist::Fail, &control);
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::NotFound);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn guards_moves_and_deletes() {
        let root = scratch("move");
        let control = Control::default();
        let file = text(root.join("src/a.txt"));
        let same = copy_one(At { fs: &LocalFs, path: &file }, At { fs: &LocalFs, path: &file }, OnExist::Overwrite, &control);
        assert_eq!(same.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(&file).unwrap(), b"a");
        let src = text(root.join("src"));
        let inside = text(root.join("src/sub/src"));
        let err = copy_one(At { fs: &LocalFs, path: &src }, At { fs: &LocalFs, path: &inside }, OnExist::Fail, &control);
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let dest = text(root.join("dest"));
        move_into(&LocalFs, std::slice::from_ref(&src), At { fs: &LocalFs, path: &dest }, OnExist::Fail, &control).unwrap();
        assert!(!root.join("src").exists());
        assert!(root.join("dest/src/sub/b.txt").exists());

        let moved = text(root.join("dest/src"));
        remove(At { fs: &LocalFs, path: &moved }, &control).unwrap();
        assert!(!root.join("dest/src").exists());
        assert!(root.join("dest").exists());
        // Deleting what is already gone is fine.
        remove(At { fs: &LocalFs, path: &moved }, &control).unwrap();

        control.cancel();
        assert!(remove(At { fs: &LocalFs, path: &dest }, &control).is_err());
        assert!(root.join("dest").exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
