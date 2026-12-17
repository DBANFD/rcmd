use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One row in a pane.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub hidden: bool,
    /// Size in bytes. Zero for directories.
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// List a directory in the default order: directories first, then files,
/// each sorted by name without regard to case. Entries that cannot be read are skipped, so one
/// locked file never hides the rest of the folder.
///
/// On Windows, `\\server` without a share lists the folder shares of that
/// server.
pub fn read_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    use crate::location::{local_user, Location};
    match Location::parse(dir, &local_user()) {
        Some(Location::Remote { key, path }) => {
            return crate::remote::list_entries(&key, &path, show_hidden);
        }
        None => return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a valid server address")),
        Some(Location::Local(_)) => {}
    }
    #[cfg(windows)]
    if let Some(server) = crate::location::unc_server(&dir.to_string_lossy()) {
        return crate::shares::list(server, show_hidden);
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        let Ok(file_type) = item.file_type() else { continue };
        let is_symlink = file_type.is_symlink();
        // On Windows the metadata comes from the directory scan itself, so
        // this does not cost an extra system call per file.
        let meta = item.metadata().ok();
        let path = item.path();
        let is_dir = if is_symlink {
            // Follow the link so a link to a folder can be entered.
            fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false)
        } else {
            file_type.is_dir()
        };
        let hidden = is_hidden(&name, meta.as_ref());
        if hidden && !show_hidden {
            continue;
        }
        entries.push(Entry {
            name,
            path,
            is_dir,
            is_symlink,
            hidden,
            size: if is_dir { 0 } else { meta.as_ref().map_or(0, |m| m.len()) },
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
        });
    }
    sort_entries(&mut entries, Sort::default());
    Ok(entries)
}

/// What a pane is ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Extension,
    Size,
    Modified,
}

impl SortKey {
    /// The key after this one, for a "next sort mode" key.
    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::Extension,
            Self::Extension => Self::Size,
            Self::Size => Self::Modified,
            Self::Modified => Self::Name,
        }
    }
}

/// A sort key and a direction. The normal direction is A to Z for name and
/// extension, largest first for size and newest first for date, because
/// that is what one usually wants to see at the top. `reverse` flips it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sort {
    pub key: SortKey,
    pub reverse: bool,
}

/// Order entries for display. Folders always come before files. Entries
/// that are equal on the key fall back to name order.
pub fn sort_entries(entries: &mut [Entry], sort: Sort) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let by_key = match sort.key {
                SortKey::Name => Ordering::Equal,
                SortKey::Extension => extension(a).cmp(&extension(b)),
                SortKey::Size => b.size.cmp(&a.size),
                SortKey::Modified => b.modified.cmp(&a.modified),
            };
            let ordered = by_key.then_with(|| by_name(a, b));
            if sort.reverse {
                ordered.reverse()
            } else {
                ordered
            }
        })
    });
}

fn by_name(a: &Entry, b: &Entry) -> Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name))
}

/// Lower case extension without the dot, empty when there is none.
/// Folders have none, so they stay in name order.
fn extension(entry: &Entry) -> String {
    if entry.is_dir {
        return String::new();
    }
    Path::new(&entry.name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

#[cfg(windows)]
fn is_hidden(_name: &str, meta: Option<&fs::Metadata>) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.is_some_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _meta: Option<&fs::Metadata>) -> bool {
    name.starts_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_sort_before_files_ignoring_case() {
        let root = std::env::temp_dir().join(format!("rc-core-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("zeta")).unwrap();
        fs::create_dir_all(root.join("Alpha")).unwrap();
        fs::write(root.join("beta.txt"), b"12345").unwrap();
        fs::write(root.join("Aardvark.txt"), b"1").unwrap();

        let names: Vec<String> = read_dir(&root, true)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["Alpha", "zeta", "Aardvark.txt", "beta.txt"]);

        let entries = read_dir(&root, true).unwrap();
        assert_eq!(entries[3].size, 5);
        assert!(entries[0].is_dir);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sort_modes_order_files_and_keep_folders_first() {
        use std::time::{Duration, UNIX_EPOCH};
        let entry = |name: &str, is_dir: bool, size: u64, age: u64| Entry {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir,
            is_symlink: false,
            hidden: false,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(age)),
        };
        let mut list = vec![
            entry("b.txt", false, 10, 300),
            entry("a.log", false, 500, 100),
            entry("c", false, 50, 200),
            entry("Zed", true, 0, 50),
            entry("alpha", true, 0, 400),
            entry("d.TXT", false, 10, 250),
        ];
        let mut order = |key, reverse| -> Vec<String> {
            sort_entries(&mut list, Sort { key, reverse });
            list.iter().map(|e| e.name.clone()).collect()
        };

        assert_eq!(order(SortKey::Name, false), ["alpha", "Zed", "a.log", "b.txt", "c", "d.TXT"]);
        assert_eq!(order(SortKey::Name, true), ["Zed", "alpha", "d.TXT", "c", "b.txt", "a.log"]);
        // No extension first, then log, then the two txt files by name.
        assert_eq!(order(SortKey::Extension, false), ["alpha", "Zed", "c", "a.log", "b.txt", "d.TXT"]);
        // Largest first, equal sizes by name.
        assert_eq!(order(SortKey::Size, false), ["alpha", "Zed", "a.log", "c", "b.txt", "d.TXT"]);
        // Newest first, folders included.
        assert_eq!(order(SortKey::Modified, false), ["alpha", "Zed", "b.txt", "d.TXT", "c", "a.log"]);
        assert_eq!(order(SortKey::Modified, true), ["Zed", "alpha", "a.log", "c", "d.TXT", "b.txt"]);
        assert_eq!(SortKey::Modified.next(), SortKey::Name);
    }
}
