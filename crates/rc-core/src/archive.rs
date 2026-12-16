//! Looking inside zip files, and taking things out of them.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::ops::Control;

/// One file or folder stored in an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Path inside the archive with `/` between the parts and no slash at
    /// the end, like `docs/readme.txt`.
    pub name: String,
    pub is_dir: bool,
    /// Size after unpacking.
    pub size: u64,
}

/// True for file names rcmd opens as an archive.
pub fn is_archive(name: &str) -> bool {
    name.to_lowercase().ends_with(".zip")
}

fn open(path: &Path) -> io::Result<ZipArchive<File>> {
    ZipArchive::new(File::open(path)?).map_err(io::Error::other)
}

/// Everything stored in the archive, in the order it is stored.
pub fn list(path: &Path) -> io::Result<Vec<Item>> {
    let mut archive = open(path)?;
    let mut items = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(io::Error::other)?;
        let name = entry.name().map_err(io::Error::other)?.replace('\\', "/");
        let name = name.trim_matches('/');
        if !name.is_empty() {
            items.push(Item { name: name.to_string(), is_dir: entry.is_dir(), size: entry.size() });
        }
    }
    Ok(items)
}

/// What is directly inside `folder` (empty text for the top of the
/// archive): folders first, then files, each by name. Folders that are
/// only implied by a longer path are included.
pub fn children(items: &[Item], folder: &str) -> Vec<Item> {
    let prefix = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let mut found: Vec<Item> = Vec::new();
    for item in items {
        let Some(rest) = item.name.strip_prefix(&prefix) else { continue };
        let (first, deeper) = match rest.split_once('/') {
            Some((first, _)) => (first, true),
            None => (rest, false),
        };
        if first.is_empty() {
            continue;
        }
        let name = format!("{prefix}{first}");
        let is_dir = deeper || item.is_dir;
        match found.iter_mut().find(|known| known.name == name) {
            Some(known) => known.is_dir |= is_dir,
            None => found.push(Item { name, is_dir, size: if deeper { 0 } else { item.size } }),
        }
    }
    found.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    found
}

/// Read the start of one stored file, at most `cap` bytes.
pub fn read_file(path: &Path, name: &str, cap: usize) -> io::Result<Vec<u8>> {
    let mut archive = open(path)?;
    let index = find(&mut archive, name)?;
    let entry = archive.by_index(index).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    entry.take(cap as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn find(archive: &mut ZipArchive<File>, name: &str) -> io::Result<usize> {
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(io::Error::other)?;
        if entry.name().map_err(io::Error::other)?.replace('\\', "/").trim_matches('/') == name {
            return Ok(index);
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, format!("{name} is not in the archive")))
}

/// Unpack `inside` (a stored file or folder; empty text for everything)
/// into `dest_dir`, keeping the last part of its name. Returns how many
/// files were written.
///
/// Nothing is overwritten: if anything that would be written exists, the
/// call stops before writing. Stored names that try to leave the target
/// folder (`..`, absolute paths, drive letters) are refused.
pub fn extract(path: &Path, inside: &str, dest_dir: &Path, control: &Control) -> io::Result<u64> {
    if !dest_dir.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "destination folder does not exist"));
    }
    let mut archive = open(path)?;
    // Keep the name of the chosen item, drop the folders above it.
    let cut = inside.rfind('/').map_or(0, |slash| slash + 1);
    let mut plan: Vec<(usize, PathBuf, bool)> = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(io::Error::other)?;
        let name = entry.name().map_err(io::Error::other)?.replace('\\', "/");
        let name = name.trim_matches('/').to_string();
        let wanted = inside.is_empty() || name == inside || name.starts_with(&format!("{inside}/"));
        if !wanted {
            continue;
        }
        let safe = entry.enclosed_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("refused: stored name {name:?} points outside the target folder"),
            )
        })?;
        // `safe` is the whole stored path; skip the part above the item.
        let relative: PathBuf = safe.components().skip(name[..cut].matches('/').count()).collect();
        plan.push((index, dest_dir.join(relative), entry.is_dir()));
    }
    if plan.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{inside} is not in the archive")));
    }
    if let Some((_, taken, _)) = plan.iter().find(|(_, target, is_dir)| !is_dir && target.exists()) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists, nothing was unpacked", taken.display()),
        ));
    }

    let mut written = 0;
    for (index, target, is_dir) in plan {
        control.check()?;
        if is_dir {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut entry = archive.by_index(index).map_err(io::Error::other)?;
        // create_new fails if the file appeared in the meantime.
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
        io::copy(&mut entry, &mut file)?;
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rc-zip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("out")).unwrap();
        root
    }

    fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for (name, content) in files {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn lists_browses_reads_and_unpacks() {
        let root = scratch("basic");
        let zip = root.join("test.zip");
        make_zip(
            &zip,
            &[("readme.txt", b"hello"), ("docs/guide.md", b"guide"), ("docs/img/logo.bin", &[1, 2, 3])],
        );
        assert!(is_archive("Backup.ZIP") && !is_archive("notes.txt"));

        let items = list(&zip).unwrap();
        assert_eq!(items.len(), 3);
        let names = |folder: &str| -> Vec<(String, bool)> {
            children(&items, folder).into_iter().map(|i| (i.name, i.is_dir)).collect()
        };
        // "docs" is not stored as an entry of its own but still shows up.
        assert_eq!(names(""), [("docs".into(), true), ("readme.txt".into(), false)]);
        assert_eq!(names("docs"), [("docs/img".into(), true), ("docs/guide.md".into(), false)]);
        assert_eq!(names("docs/img"), [("docs/img/logo.bin".into(), false)]);

        assert_eq!(read_file(&zip, "docs/guide.md", 100).unwrap(), b"guide");
        assert_eq!(read_file(&zip, "readme.txt", 2).unwrap(), b"he");
        assert!(read_file(&zip, "missing", 10).is_err());

        let control = Control::default();
        // A folder keeps its own name but not the folders above it.
        assert_eq!(extract(&zip, "docs/img", &root.join("out"), &control).unwrap(), 1);
        assert_eq!(fs::read(root.join("out/img/logo.bin")).unwrap(), [1, 2, 3]);
        assert_eq!(extract(&zip, "readme.txt", &root.join("out"), &control).unwrap(), 1);
        // Everything: readme.txt is already there, so nothing is written.
        let err = extract(&zip, "", &root.join("out"), &control).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(!root.join("out/docs").exists());
        fs::remove_file(root.join("out/readme.txt")).unwrap();
        assert_eq!(extract(&zip, "", &root.join("out"), &control).unwrap(), 3);
        assert_eq!(fs::read(root.join("out/docs/guide.md")).unwrap(), b"guide");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn names_that_climb_out_are_refused() {
        let root = scratch("slip");
        let zip = root.join("evil.zip");
        make_zip(&zip, &[("ok.txt", b"fine"), ("../escaped.txt", b"bad")]);
        let err = extract(&zip, "", &root.join("out"), &Control::default()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!root.join("escaped.txt").exists());
        assert!(!root.join("out/ok.txt").exists(), "nothing is written when one name is refused");
        fs::remove_dir_all(&root).unwrap();
    }
}
