use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::entry::{read_dir, Entry};

/// State of one file pane: where it is, what it shows, what is selected.
#[derive(Debug)]
pub struct Pane {
    pub cwd: PathBuf,
    /// The rows on screen: everything in the folder that matches the filter.
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub show_hidden: bool,
    /// Set when the last listing failed (access denied and so on).
    pub error: Option<String>,
    /// Everything in the folder, before the filter.
    all: Vec<Entry>,
    filter: String,
    /// Names of marked entries. A mark survives the filter hiding its row.
    marked: HashSet<String>,
}

impl Pane {
    pub fn new(cwd: PathBuf) -> Self {
        let mut pane = Self {
            cwd,
            entries: Vec::new(),
            selected: 0,
            show_hidden: false,
            error: None,
            all: Vec::new(),
            filter: String::new(),
            marked: HashSet::new(),
        };
        pane.reload();
        pane
    }

    /// Read the current directory again, keeping the cursor on the same
    /// name when it still exists. Filter and marks are kept too.
    pub fn reload(&mut self) {
        let keep = self.selected_entry().map(|e| e.name.clone());
        match read_dir(&self.cwd, self.show_hidden) {
            Ok(entries) => {
                self.all = entries;
                self.error = None;
            }
            Err(err) => {
                self.all.clear();
                self.error = Some(format!("{}: {err}", self.cwd.display()));
            }
        }
        let all = &self.all;
        self.marked.retain(|name| all.iter().any(|e| &e.name == name));
        self.apply_filter(keep.as_deref());
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.entries.get(self.selected)
    }

    /// Move the cursor by `delta` rows, stopping at the first and last row.
    pub fn move_by(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.entries.len() - 1;
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    pub fn select_last(&mut self) {
        self.selected = self.entries.len().saturating_sub(1);
    }

    /// Enter the selected directory. Returns false when the selection is
    /// a file (opening files is the front end's decision).
    pub fn enter(&mut self) -> bool {
        let Some(entry) = self.selected_entry() else { return false };
        if !entry.is_dir {
            return false;
        }
        let target = entry.path.clone();
        self.change_dir(target);
        true
    }

    /// Go to the parent directory and put the cursor on the folder we left.
    pub fn go_up(&mut self) {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else { return };
        let came_from = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        if self.change_dir(parent) {
            if let Some(name) = came_from {
                self.select_name(&name);
            }
        }
    }

    /// Switch to `dir`, dropping the filter and the marks. When `dir`
    /// cannot be read the pane stays where it was and `error` says why.
    /// Returns true on success.
    pub fn change_dir(&mut self, dir: PathBuf) -> bool {
        match read_dir(&dir, self.show_hidden) {
            Ok(entries) => {
                self.cwd = dir;
                self.all = entries;
                self.filter.clear();
                self.marked.clear();
                self.error = None;
                self.apply_filter(None);
                true
            }
            Err(err) => {
                self.error = Some(format!("{}: {err}", dir.display()));
                false
            }
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.reload();
    }

    /// Put the cursor on the entry called `name`, when there is one.
    pub fn select_name(&mut self, name: &str) {
        if let Some(index) = self.entries.iter().position(|e| e.name == name) {
            self.selected = index;
        }
    }

    // Filter: only names that contain the typed text are shown.

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Number of entries in the folder, whatever the filter shows.
    pub fn total(&self) -> usize {
        self.all.len()
    }

    pub fn push_filter(&mut self, c: char) {
        self.filter.push(c);
        self.refilter();
    }

    pub fn pop_filter(&mut self) {
        self.filter.pop();
        self.refilter();
    }

    pub fn clear_filter(&mut self) {
        self.filter.clear();
        self.refilter();
    }

    fn refilter(&mut self) {
        let keep = self.selected_entry().map(|e| e.name.clone());
        self.apply_filter(keep.as_deref());
    }

    fn apply_filter(&mut self, keep: Option<&str>) {
        let needle = self.filter.to_lowercase();
        self.entries = self
            .all
            .iter()
            .filter(|e| needle.is_empty() || e.name.to_lowercase().contains(&needle))
            .cloned()
            .collect();
        self.selected = keep
            .and_then(|name| self.entries.iter().position(|e| e.name == name))
            .unwrap_or(0);
    }

    // Marks: the set of entries the next copy, move or delete acts on.

    pub fn is_marked(&self, entry: &Entry) -> bool {
        self.marked.contains(&entry.name)
    }

    pub fn marked_count(&self) -> usize {
        self.marked.len()
    }

    /// Total size of the marked files. Folders count as zero.
    pub fn marked_size(&self) -> u64 {
        self.all
            .iter()
            .filter(|e| self.marked.contains(&e.name))
            .map(|e| e.size)
            .sum()
    }

    /// Mark or unmark the entry under the cursor.
    pub fn toggle_mark(&mut self) {
        let Some(name) = self.selected_entry().map(|e| e.name.clone()) else { return };
        if !self.marked.remove(&name) {
            self.marked.insert(name);
        }
    }

    /// Mark every row that is on screen (so with a filter, the matches).
    pub fn mark_all(&mut self) {
        self.marked.extend(self.entries.iter().map(|e| e.name.clone()));
    }

    pub fn clear_marks(&mut self) {
        self.marked.clear();
    }

    /// What an operation should act on: the marked entries in listing
    /// order, or the entry under the cursor when nothing is marked.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.marked.is_empty() {
            return self.selected_entry().map(|e| e.path.clone()).into_iter().collect();
        }
        self.all
            .iter()
            .filter(|e| self.marked.contains(&e.name))
            .map(|e| e.path.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rc-pane-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn go_up_selects_the_folder_we_left() {
        let root = scratch("up");
        for dir in ["a", "b", "c"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }

        let mut pane = Pane::new(root.clone());
        pane.move_by(1);
        assert_eq!(pane.selected_entry().unwrap().name, "b");
        assert!(pane.enter());
        assert_eq!(pane.cwd, root.join("b"));
        pane.go_up();
        assert_eq!(pane.cwd, root);
        assert_eq!(pane.selected_entry().unwrap().name, "b");

        pane.move_by(100);
        assert_eq!(pane.selected, 2);
        pane.move_by(-100);
        assert_eq!(pane.selected, 0);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn filter_narrows_the_rows_and_marks_survive_it() {
        let root = scratch("filter");
        fs::create_dir_all(root.join("Reports")).unwrap();
        fs::write(root.join("report-2026.txt"), b"12345").unwrap();
        fs::write(root.join("notes.txt"), b"12").unwrap();
        fs::write(root.join("todo.md"), b"1").unwrap();

        let mut pane = Pane::new(root.clone());
        assert_eq!(pane.targets(), [root.join("Reports")]);

        pane.select_name("notes.txt");
        pane.toggle_mark();
        for c in "REP".chars() {
            pane.push_filter(c);
        }
        let shown: Vec<&str> = pane.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(shown, ["Reports", "report-2026.txt"]);
        assert_eq!(pane.total(), 4);

        // Marking all takes the two matches and keeps the hidden mark.
        pane.mark_all();
        assert_eq!(pane.marked_count(), 3);
        assert_eq!(pane.marked_size(), 7);
        pane.clear_filter();
        assert_eq!(pane.entries.len(), 4);
        assert_eq!(
            pane.targets(),
            [root.join("Reports"), root.join("notes.txt"), root.join("report-2026.txt")]
        );

        // A marked file that is gone after a reload drops out of the marks.
        fs::remove_file(root.join("notes.txt")).unwrap();
        pane.reload();
        assert_eq!(pane.marked_count(), 2);

        // Changing folder drops filter and marks.
        pane.push_filter('r');
        pane.select_name("Reports");
        assert!(pane.enter());
        assert_eq!(pane.filter(), "");
        assert_eq!(pane.marked_count(), 0);

        fs::remove_dir_all(&root).unwrap();
    }
}
