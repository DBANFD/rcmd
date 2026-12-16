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

/// List a directory: directories first, then files, each sorted by name
/// without regard to case. Entries that cannot be read are skipped, so one
/// locked file never hides the rest of the folder.
pub fn read_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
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
    entries.sort_by(compare);
    Ok(entries)
}

fn compare(a: &Entry, b: &Entry) -> Ordering {
    b.is_dir
        .cmp(&a.is_dir)
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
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
}
