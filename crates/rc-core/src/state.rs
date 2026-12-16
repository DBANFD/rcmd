//! What rcmd remembers between runs: the two folders, their sort and
//! hidden file setting, the active pane and the bookmarks.
//!
//! The file is plain `key=value` lines so it can be read and fixed by hand.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::entry::{Sort, SortKey};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaneState {
    pub dir: Option<PathBuf>,
    pub sort: Sort,
    pub show_hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    pub panes: [PaneState; 2],
    pub active: usize,
    pub bookmarks: Vec<PathBuf>,
}

/// Where the state file lives: `%APPDATA%\rcmd\state.txt` on Windows,
/// `~/.config/rcmd/state.txt` elsewhere. The variable `RCMD_STATE_FILE`
/// overrides it. None when no home can be found.
pub fn default_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RCMD_STATE_FILE") {
        return Some(PathBuf::from(path));
    }
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    base.map(|dir| dir.join("rcmd").join("state.txt"))
}

impl State {
    /// Read the state file. A missing or damaged file gives the defaults;
    /// lines that are not understood are skipped.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.to_text())
    }

    fn parse(text: &str) -> Self {
        let mut state = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            match key {
                "active" => state.active = usize::from(value == "1"),
                "bookmark" if !value.is_empty() => state.bookmarks.push(PathBuf::from(value)),
                _ => {
                    let (index, field) = match key.split_once('.') {
                        Some(("left", field)) => (0, field),
                        Some(("right", field)) => (1, field),
                        _ => continue,
                    };
                    let pane = &mut state.panes[index];
                    match field {
                        "dir" if !value.is_empty() => pane.dir = Some(PathBuf::from(value)),
                        "hidden" => pane.show_hidden = value == "1",
                        "sort" => pane.sort.key = parse_key(value),
                        "reverse" => pane.sort.reverse = value == "1",
                        _ => {}
                    }
                }
            }
        }
        state
    }

    fn to_text(&self) -> String {
        let mut text = String::from("# rcmd state, written on exit\n");
        text.push_str(&format!("active={}\n", self.active.min(1)));
        for (name, pane) in ["left", "right"].iter().zip(&self.panes) {
            if let Some(dir) = &pane.dir {
                text.push_str(&format!("{name}.dir={}\n", dir.display()));
            }
            text.push_str(&format!("{name}.sort={}\n", key_name(pane.sort.key)));
            text.push_str(&format!("{name}.reverse={}\n", u8::from(pane.sort.reverse)));
            text.push_str(&format!("{name}.hidden={}\n", u8::from(pane.show_hidden)));
        }
        for bookmark in &self.bookmarks {
            text.push_str(&format!("bookmark={}\n", bookmark.display()));
        }
        text
    }
}

fn key_name(key: SortKey) -> &'static str {
    match key {
        SortKey::Name => "name",
        SortKey::Extension => "extension",
        SortKey::Size => "size",
        SortKey::Modified => "modified",
    }
}

fn parse_key(value: &str) -> SortKey {
    match value {
        "extension" => SortKey::Extension,
        "size" => SortKey::Size,
        "modified" => SortKey::Modified,
        _ => SortKey::Name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_survives_a_save_and_load() {
        let path = std::env::temp_dir()
            .join(format!("rc-state-{}", std::process::id()))
            .join("state.txt");
        let state = State {
            panes: [
                PaneState {
                    dir: Some(PathBuf::from("/data/with = sign")),
                    sort: Sort { key: SortKey::Size, reverse: true },
                    show_hidden: true,
                },
                PaneState { dir: Some(PathBuf::from("/tmp")), ..PaneState::default() },
            ],
            active: 1,
            bookmarks: vec![PathBuf::from("/a b"), PathBuf::from("/c")],
        };
        state.save(&path).unwrap();
        assert_eq!(State::load(&path), state);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_missing_or_odd_file_gives_defaults() {
        assert_eq!(State::load(Path::new("/no/such/rcmd/state.txt")), State::default());
        let state = State::parse("garbage\nleft.sort=nonsense\nactive=7\nright.dir=\n# note\n");
        assert_eq!(state, State::default());
    }
}
