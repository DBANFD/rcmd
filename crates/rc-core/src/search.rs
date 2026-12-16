//! Finding files by name below a folder.

use std::fs;
use std::path::{Path, PathBuf};

use crate::ops::Control;

/// What a search found.
#[derive(Debug, Default)]
pub struct Found {
    pub hits: Vec<PathBuf>,
    /// True when the search stopped at the limit and there may be more.
    pub more: bool,
}

/// Walk `root` and collect files and folders whose name matches
/// `pattern`, at most `limit` of them. Links to folders are not followed
/// and folders that cannot be read are skipped. Stops early when
/// `control` is cancelled.
pub fn find(root: &Path, pattern: &str, control: &Control, limit: usize) -> Found {
    let mut found = Found::default();
    let pattern = pattern.trim().to_lowercase();
    if pattern.is_empty() {
        return found;
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(items) = fs::read_dir(&dir) else { continue };
        for item in items.flatten() {
            if control.is_cancelled() {
                return found;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if matches_lower(&name.to_lowercase(), &pattern) {
                if found.hits.len() == limit {
                    found.more = true;
                    return found;
                }
                found.hits.push(item.path());
            }
            // file_type does not follow links, so a link to a folder is
            // reported as a link and never walked into.
            if item.file_type().map(|t| t.is_dir()).unwrap_or(false) && !is_junction(&item) {
                pending.push(item.path());
            }
        }
    }
    found.hits.sort();
    found
}

/// Does `name` match `pattern`? Without wildcards the pattern only has to
/// appear somewhere in the name. With `*` (any run of characters) or `?`
/// (any one character) the whole name has to match. Case is ignored.
pub fn name_matches(name: &str, pattern: &str) -> bool {
    matches_lower(&name.to_lowercase(), &pattern.to_lowercase())
}

fn matches_lower(name: &str, pattern: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return name.contains(pattern);
    }
    let name: Vec<char> = name.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    // Classic wildcard match with one backtrack point for the last star.
    let (mut n, mut p) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            n += 1;
            p += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(windows)]
fn is_junction(item: &fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    item.metadata()
        .map(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn is_junction(_item: &fs::DirEntry) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_as_documented() {
        assert!(name_matches("Report-2026.TXT", "report"));
        assert!(name_matches("Report-2026.TXT", "2026"));
        assert!(!name_matches("Report-2026.TXT", "2025"));
        assert!(name_matches("Report-2026.TXT", "*.txt"));
        assert!(name_matches("Report-2026.TXT", "rep*26.t?t"));
        assert!(!name_matches("Report-2026.TXT", "*.log"));
        assert!(!name_matches("Report", "reports"));
        assert!(name_matches("a", "*"));
        assert!(name_matches("abc", "a*c*"));
        assert!(!name_matches("abc", "a?"));
        assert!(name_matches("", "*"));
    }

    #[test]
    fn find_walks_the_tree_and_respects_the_limit() {
        let root = std::env::temp_dir().join(format!("rc-search-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/logs")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a/logs/app.log"), b"1").unwrap();
        fs::write(root.join("a/readme.md"), b"1").unwrap();
        fs::write(root.join("b/APP.LOG"), b"1").unwrap();
        fs::write(root.join("b/other.txt"), b"1").unwrap();

        let control = Control::default();
        let found = find(&root, "*.log", &control, 100);
        assert_eq!(found.hits, [root.join("a/logs/app.log"), root.join("b/APP.LOG")]);
        assert!(!found.more);

        // Folders match by name as well.
        let found = find(&root, "log", &control, 100);
        assert_eq!(found.hits.len(), 3);

        let found = find(&root, "*", &control, 2);
        assert_eq!(found.hits.len(), 2);
        assert!(found.more);

        assert!(find(&root, "   ", &control, 100).hits.is_empty());
        control.cancel();
        assert!(find(&root, "*", &control, 100).hits.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
