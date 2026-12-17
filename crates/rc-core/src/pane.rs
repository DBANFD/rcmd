use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::entry::{read_dir, sort_entries, Entry, Sort, SortKey};
use crate::location::{local_user, Location};

/// State of one file pane: where it is, what it shows, what is selected.
#[derive(Debug)]
pub struct Pane {
    pub cwd: PathBuf,
    /// The rows on screen: everything in the folder that matches the filter.
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub show_hidden: bool,
    /// How the rows are ordered. Kept when the folder changes.
    pub sort: Sort,
    /// Set when the last listing failed (access denied and so on).
    pub error: Option<String>,
    /// Everything in the folder, before the filter.
    all: Vec<Entry>,
    filter: String,
    /// Names of marked entries. A mark survives the filter hiding its row.
    marked: HashSet<String>,
    /// Folders visited, oldest first, and where in that list we are now.
    history: Vec<PathBuf>,
    history_pos: usize,
}

/// Where a pane is asked to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nav {
    To(PathBuf),
    /// Into the folder under the cursor.
    Enter,
    Up,
    Back,
    Forward,
    /// Read the current folder again, keeping cursor, filter and marks.
    Reload,
}

/// A folder to read and what to do with the result. Made by `Pane::plan`,
/// finished by `Pane::apply`.
#[derive(Debug)]
pub struct Request {
    pub dir: PathBuf,
    pub show_hidden: bool,
    /// Name to put the cursor on afterwards.
    pub select: Option<String>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Visit,
    History(usize),
    Reload,
}

/// How many visited folders a pane remembers.
const HISTORY_LIMIT: usize = 100;

impl Pane {
    pub fn new(cwd: PathBuf) -> Self {
        Self::open(cwd, Sort::default(), false)
    }

    /// A pane on `cwd` with a given sort and hidden file setting.
    pub fn open(cwd: PathBuf, sort: Sort, show_hidden: bool) -> Self {
        let mut pane = Self {
            history: vec![cwd.clone()],
            history_pos: 0,
            cwd,
            entries: Vec::new(),
            selected: 0,
            show_hidden,
            sort,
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
        self.go(Nav::Reload);
    }

    /// Work out what `nav` would load, without touching the disk. None
    /// when there is nowhere to go (no parent, no history, not a folder).
    ///
    /// Together with `apply` this lets a front end read the folder on
    /// another thread, so a slow drive cannot freeze the screen.
    pub fn plan(&self, nav: Nav) -> Option<Request> {
        let leaving = |dir: &Path| {
            // Coming out of a folder into its parent, land on that folder.
            let place = Location::parse(&self.cwd, &local_user())?;
            (place.parent()?.to_path() == dir).then(|| place.name()).flatten()
        };
        let (dir, kind, select) = match nav {
            Nav::To(dir) => (dir, Kind::Visit, None),
            Nav::Enter => {
                let entry = self.selected_entry().filter(|e| e.is_dir)?;
                (entry.path.clone(), Kind::Visit, None)
            }
            Nav::Up => {
                let here = self.cwd.to_string_lossy();
                if crate::location::unc_server(&here).is_some() {
                    // Nothing is above a server.
                    return None;
                }
                // The top of a network share has no parent folder, but
                // the server with its list of shares is one step up.
                if let Some((server, share)) = crate::location::unc_share_parent(&here) {
                    (PathBuf::from(server), Kind::Visit, Some(share.to_string()))
                } else {
                    // Works for local folders and for server addresses.
                    let place = Location::parse(&self.cwd, &local_user())?;
                    let parent = place.parent()?.to_path();
                    (parent, Kind::Visit, place.name())
                }
            }
            Nav::Back => {
                let index = self.history_pos.checked_sub(1)?;
                let dir = self.history[index].clone();
                let select = leaving(&dir);
                (dir, Kind::History(index), select)
            }
            Nav::Forward => {
                let index = self.history_pos + 1;
                let dir = self.history.get(index)?.clone();
                (dir, Kind::History(index), None)
            }
            Nav::Reload => {
                let select = self.selected_entry().map(|e| e.name.clone());
                (self.cwd.clone(), Kind::Reload, select)
            }
        };
        Some(Request { dir, show_hidden: self.show_hidden, select, kind })
    }

    /// Put the result of reading `request.dir` into the pane. On an error
    /// the pane stays where it was and `error` says why. Returns true on
    /// success.
    pub fn apply(&mut self, request: Request, listing: io::Result<Vec<Entry>>) -> bool {
        let mut entries = match listing {
            Ok(entries) => entries,
            Err(err) => {
                self.error = Some(format!("{}: {err}", request.dir.display()));
                if matches!(request.kind, Kind::Reload) {
                    // The folder we are showing can no longer be read.
                    self.all.clear();
                    self.apply_filter(None);
                }
                return false;
            }
        };
        sort_entries(&mut entries, self.sort);
        self.all = entries;
        self.error = None;
        match request.kind {
            Kind::Reload => {
                let all = &self.all;
                self.marked.retain(|name| all.iter().any(|e| &e.name == name));
            }
            Kind::Visit | Kind::History(_) => {
                self.cwd = request.dir;
                self.filter.clear();
                self.marked.clear();
            }
        }
        match request.kind {
            Kind::Visit => {
                // A new visit cuts off whatever "forward" pointed at.
                self.history.truncate(self.history_pos + 1);
                if self.history.last() != Some(&self.cwd) {
                    self.history.push(self.cwd.clone());
                }
                if self.history.len() > HISTORY_LIMIT {
                    self.history.remove(0);
                }
                self.history_pos = self.history.len() - 1;
            }
            Kind::History(index) => self.history_pos = index.min(self.history.len() - 1),
            Kind::Reload => {}
        }
        self.apply_filter(request.select.as_deref());
        true
    }

    /// Plan, read and apply in one go, on the calling thread.
    fn go(&mut self, nav: Nav) -> bool {
        let Some(request) = self.plan(nav) else { return false };
        let listing = read_dir(&request.dir, request.show_hidden);
        self.apply(request, listing)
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
    /// a file (opening files is the front end's decision) or the folder
    /// cannot be read.
    pub fn enter(&mut self) -> bool {
        self.go(Nav::Enter)
    }

    /// Go to the parent directory and put the cursor on the folder we left.
    pub fn go_up(&mut self) {
        self.go(Nav::Up);
    }

    /// Switch to `dir`, dropping the filter and the marks. When `dir`
    /// cannot be read the pane stays where it was and `error` says why.
    /// Returns true on success.
    pub fn change_dir(&mut self, dir: PathBuf) -> bool {
        self.go(Nav::To(dir))
    }

    /// Go to the folder visited before this one. Returns false when there
    /// is none or it cannot be read any more.
    pub fn back(&mut self) -> bool {
        self.go(Nav::Back)
    }

    /// Undo a `back`.
    pub fn forward(&mut self) -> bool {
        self.go(Nav::Forward)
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

    /// Sort by `key`. Asking for the key that is already active flips the
    /// direction. The cursor stays on the same entry.
    pub fn sort_by(&mut self, key: SortKey) {
        let reverse = self.sort.key == key && !self.sort.reverse;
        self.set_sort(Sort { key, reverse });
    }

    /// Flip the direction of the current sort.
    pub fn reverse_sort(&mut self) {
        self.set_sort(Sort { reverse: !self.sort.reverse, ..self.sort });
    }

    fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
        sort_entries(&mut self.all, sort);
        self.refilter();
    }

    /// Total size of the files on screen. Folders count as zero.
    pub fn shown_size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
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

    /// Everything in the folder, whatever the filter shows.
    pub fn all_entries(&self) -> &[Entry] {
        &self.all
    }

    /// Replace the marks with every entry `wanted` says yes to. Returns
    /// how many were marked.
    pub fn mark_where(&mut self, wanted: impl Fn(&Entry) -> bool) -> usize {
        self.marked = self.all.iter().filter(|e| wanted(e)).map(|e| e.name.clone()).collect();
        self.marked.len()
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

    #[test]
    fn sorting_keeps_the_cursor_and_survives_a_folder_change() {
        let root = scratch("sort");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("big.txt"), vec![0u8; 300]).unwrap();
        fs::write(root.join("mid.log"), vec![0u8; 20]).unwrap();
        fs::write(root.join("small.txt"), b"1").unwrap();
        fs::write(root.join("sub/one.txt"), b"1").unwrap();
        fs::write(root.join("sub/two.txt"), b"12345").unwrap();

        let names = |pane: &Pane| -> Vec<String> {
            pane.entries.iter().map(|e| e.name.clone()).collect()
        };
        let mut pane = Pane::new(root.clone());
        assert_eq!(pane.shown_size(), 321);
        pane.select_name("mid.log");

        pane.sort_by(SortKey::Size);
        assert_eq!(names(&pane), ["sub", "big.txt", "mid.log", "small.txt"]);
        assert_eq!(pane.selected_entry().unwrap().name, "mid.log");

        // The same key again flips the direction; folders stay on top.
        pane.sort_by(SortKey::Size);
        assert_eq!(names(&pane), ["sub", "small.txt", "mid.log", "big.txt"]);
        pane.reverse_sort();
        assert_eq!(names(&pane), ["sub", "big.txt", "mid.log", "small.txt"]);

        // The filter and a reload keep the order.
        pane.push_filter('t');
        assert_eq!(names(&pane), ["big.txt", "small.txt"]);
        assert_eq!(pane.shown_size(), 301);
        pane.clear_filter();
        pane.reload();
        assert_eq!(names(&pane), ["sub", "big.txt", "mid.log", "small.txt"]);

        // Still by size inside another folder.
        pane.select_name("sub");
        assert!(pane.enter());
        assert_eq!(names(&pane), ["two.txt", "one.txt"]);

        // A different key starts in its normal direction.
        pane.sort_by(SortKey::Name);
        assert_eq!(pane.sort, Sort { key: SortKey::Name, reverse: false });
        assert_eq!(names(&pane), ["one.txt", "two.txt"]);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn back_and_forward_walk_the_visited_folders() {
        let root = scratch("history");
        fs::create_dir_all(root.join("a/deep")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();

        let mut pane = Pane::new(root.clone());
        assert!(!pane.back());
        pane.change_dir(root.join("a"));
        pane.change_dir(root.join("a/deep"));
        pane.change_dir(root.join("b"));

        assert!(pane.back());
        assert_eq!(pane.cwd, root.join("a/deep"));
        assert!(pane.back());
        assert_eq!(pane.cwd, root.join("a"));
        // Stepping out of "deep" puts the cursor on it.
        assert_eq!(pane.selected_entry().unwrap().name, "deep");
        assert!(pane.forward());
        assert_eq!(pane.cwd, root.join("a/deep"));

        // A new visit drops the forward part ("b").
        pane.go_up();
        assert_eq!(pane.cwd, root.join("a"));
        assert!(!pane.forward());
        assert!(pane.back());
        assert_eq!(pane.cwd, root.join("a/deep"));

        // A folder that is gone gives an error and leaves the pane alone.
        fs::remove_dir_all(root.join("a/deep")).unwrap();
        pane.change_dir(root.join("b"));
        assert!(!pane.back());
        assert_eq!(pane.cwd, root.join("b"));
        assert!(pane.error.is_some());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn plan_and_apply_work_without_reading_in_between() {
        let root = scratch("plan");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/file.txt"), b"1").unwrap();
        fs::write(root.join("top.txt"), b"1").unwrap();

        let mut pane = Pane::new(root.clone());
        assert!(pane.plan(Nav::Back).is_none());
        pane.select_name("top.txt");
        assert!(pane.plan(Nav::Enter).is_none(), "a file is not entered");

        // Read the folder ourselves, as a worker thread would.
        pane.select_name("a");
        let request = pane.plan(Nav::Enter).unwrap();
        assert_eq!(request.dir, root.join("a"));
        let listing = read_dir(&request.dir, request.show_hidden);
        assert!(pane.apply(request, listing));
        assert_eq!(pane.cwd, root.join("a"));
        assert_eq!(pane.entries[0].name, "file.txt");

        // Up selects the folder we left; the caller may override that.
        let request = pane.plan(Nav::Up).unwrap();
        assert_eq!(request.select.as_deref(), Some("a"));
        let mut request = request;
        request.select = Some("top.txt".into());
        let listing = read_dir(&request.dir, false);
        assert!(pane.apply(request, listing));
        assert_eq!(pane.selected_entry().unwrap().name, "top.txt");

        // A failed read leaves the pane where it is.
        let request = pane.plan(Nav::To(root.join("missing"))).unwrap();
        let listing = read_dir(&request.dir, false);
        assert!(!pane.apply(request, listing));
        assert_eq!(pane.cwd, root);
        assert!(pane.error.is_some());

        // Marking by rule.
        assert_eq!(pane.mark_where(|e| e.name.ends_with(".txt")), 1);
        assert_eq!(pane.targets(), [root.join("top.txt")]);
        assert_eq!(pane.all_entries().len(), 2);

        fs::remove_dir_all(&root).unwrap();
    }
}
