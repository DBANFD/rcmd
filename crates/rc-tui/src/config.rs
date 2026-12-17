//! The optional config file: colours and key bindings.
//!
//! Plain text, one setting per line, in two sections:
//!
//! ```text
//! [colors]
//! cursor = blue
//! marked = #ffaa00
//!
//! [keys]
//! ctrl+h = toggle-hidden
//! f4 = none
//! ```
//!
//! Anything not mentioned keeps its default. Lines that are not understood
//! are reported in the status line at start and otherwise ignored.

use std::collections::HashMap;
use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Color;

/// The colours of the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Border of the active pane.
    pub border: Color,
    pub inactive: Color,
    /// Background and text of the cursor row and of key bar labels.
    pub cursor: Color,
    pub cursor_text: Color,
    pub marked: Color,
    pub folder: Color,
    pub hidden: Color,
    /// Column titles.
    pub header: Color,
    /// Borders of dialogs.
    pub dialog: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            border: Color::Cyan,
            inactive: Color::DarkGray,
            cursor: Color::Cyan,
            cursor_text: Color::Black,
            marked: Color::Yellow,
            folder: Color::White,
            hidden: Color::DarkGray,
            header: Color::Yellow,
            dialog: Color::Yellow,
        }
    }
}

/// Everything a key can be bound to in the file panes. Cursor movement,
/// Enter, Backspace, Tab and Esc are fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Help,
    Properties,
    View,
    Copy,
    Move,
    MakeDir,
    Delete,
    NextSort,
    ReverseSort,
    SortName,
    SortExtension,
    SortDate,
    SortSize,
    Quit,
    Back,
    Forward,
    Bookmarks,
    Mark,
    MarkAll,
    Reload,
    ToggleHidden,
    DriveLeft,
    DriveRight,
    CopyPath,
    CompareFiles,
    ComparePanes,
    Search,
    CommandLine,
    GoTo,
}

/// Names used in the config file, with the default keys.
const ACTIONS: [(&str, Action, &[&str]); 29] = [
    ("help", Action::Help, &["f1"]),
    ("properties", Action::Properties, &["f2"]),
    ("view", Action::View, &["f3"]),
    ("copy", Action::Copy, &["f5"]),
    ("move", Action::Move, &["f6"]),
    ("new-folder", Action::MakeDir, &["f7"]),
    ("delete", Action::Delete, &["f8", "delete"]),
    ("next-sort", Action::NextSort, &["f9"]),
    ("reverse-sort", Action::ReverseSort, &["shift+f9"]),
    ("sort-name", Action::SortName, &["ctrl+f3"]),
    ("sort-extension", Action::SortExtension, &["ctrl+f4"]),
    ("sort-date", Action::SortDate, &["ctrl+f5"]),
    ("sort-size", Action::SortSize, &["ctrl+f6"]),
    ("quit", Action::Quit, &["f10", "ctrl+q"]),
    ("back", Action::Back, &["alt+left"]),
    ("forward", Action::Forward, &["alt+right"]),
    ("bookmarks", Action::Bookmarks, &["ctrl+d"]),
    ("mark", Action::Mark, &["insert"]),
    ("mark-all", Action::MarkAll, &["ctrl+a"]),
    ("reload", Action::Reload, &["ctrl+r"]),
    ("toggle-hidden", Action::ToggleHidden, &["alt+h"]),
    ("drive-left", Action::DriveLeft, &["alt+f1"]),
    ("drive-right", Action::DriveRight, &["alt+f2"]),
    ("copy-path", Action::CopyPath, &["ctrl+p"]),
    ("compare-files", Action::CompareFiles, &["alt+c"]),
    ("compare-panes", Action::ComparePanes, &["alt+d"]),
    ("search", Action::Search, &["alt+f7", "ctrl+f"]),
    ("command-line", Action::CommandLine, &["ctrl+o"]),
    ("go-to", Action::GoTo, &["ctrl+g"]),
];

type Key = (KeyCode, KeyModifiers);

#[derive(Debug, Clone)]
pub struct Config {
    pub theme: Theme,
    keys: HashMap<Key, Action>,
    /// Lines of the file that could not be used, for the status line.
    pub problems: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        let mut keys = HashMap::new();
        for (_, action, defaults) in ACTIONS {
            for text in defaults {
                keys.insert(parse_key(text).expect("default keys are valid"), action);
            }
        }
        Self { theme: Theme::default(), keys, problems: Vec::new() }
    }
}

/// `%APPDATA%\rcmd\config.txt` on Windows, `~/.config/rcmd/config.txt`
/// elsewhere, or the file named in `RCMD_CONFIG_FILE`.
pub fn default_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RCMD_CONFIG_FILE") {
        return Some(PathBuf::from(path));
    }
    rc_core::state::default_path().map(|state| state.with_file_name("config.txt"))
}

impl Config {
    /// The defaults with the config file, if there is one, applied on top.
    pub fn load() -> Self {
        default_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Self {
        let mut config = Self::default();
        let mut section = String::new();
        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                section = name.trim().to_lowercase();
                continue;
            }
            let used = line.split_once('=').is_some_and(|(key, value)| {
                let (key, value) = (key.trim().to_lowercase(), value.trim().to_lowercase());
                match section.as_str() {
                    "colors" | "colours" => config.set_color(&key, &value),
                    "keys" => config.set_key(&key, &value),
                    _ => false,
                }
            });
            if !used {
                config.problems.push(format!("config line {}: {line}", number + 1));
            }
        }
        config
    }

    fn set_color(&mut self, name: &str, value: &str) -> bool {
        let Some(color) = parse_color(value) else { return false };
        let theme = &mut self.theme;
        let slot = match name {
            "border" => &mut theme.border,
            "inactive" => &mut theme.inactive,
            "cursor" => &mut theme.cursor,
            "cursor-text" => &mut theme.cursor_text,
            "marked" => &mut theme.marked,
            "folder" => &mut theme.folder,
            "hidden" => &mut theme.hidden,
            "header" => &mut theme.header,
            "dialog" => &mut theme.dialog,
            _ => return false,
        };
        *slot = color;
        true
    }

    fn set_key(&mut self, key: &str, action: &str) -> bool {
        let Some(key) = parse_key(key) else { return false };
        if action == "none" {
            self.keys.remove(&key);
            return true;
        }
        let Some((_, action, _)) = ACTIONS.iter().find(|(name, _, _)| *name == action) else {
            return false;
        };
        self.keys.insert(key, *action);
        true
    }

    /// The action bound to a key press, if any.
    pub fn action(&self, key: &KeyEvent) -> Option<Action> {
        self.keys.get(&normalize(key.code, key.modifiers)).copied()
    }
}

/// Letters are stored in lower case without Shift, so "ctrl+a" matches
/// however the terminal reports the letter.
fn normalize(code: KeyCode, modifiers: KeyModifiers) -> Key {
    let mut modifiers = modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
    let code = match code {
        KeyCode::Char(c) => {
            modifiers.remove(KeyModifiers::SHIFT);
            KeyCode::Char(c.to_ascii_lowercase())
        }
        other => other,
    };
    (code, modifiers)
}

/// "ctrl+f3", "alt+h", "shift+f9", "insert", "delete", "ctrl+a"...
/// A bare letter or digit is refused, because typing filters the pane.
fn parse_key(text: &str) -> Option<Key> {
    let mut modifiers = KeyModifiers::NONE;
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let name = parts.pop()?;
    for part in parts {
        modifiers |= match part {
            "ctrl" | "control" => KeyModifiers::CONTROL,
            "alt" => KeyModifiers::ALT,
            "shift" => KeyModifiers::SHIFT,
            _ => return None,
        };
    }
    let code = match name {
        "insert" | "ins" => KeyCode::Insert,
        "delete" | "del" => KeyCode::Delete,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        _ => {
            if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                if !(1..=12).contains(&number) {
                    return None;
                }
                KeyCode::F(number)
            } else {
                let mut chars = name.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else { return None };
                // Needs Ctrl or Alt, and not both: that is AltGr on Windows.
                let ctrl = modifiers.contains(KeyModifiers::CONTROL);
                let alt = modifiers.contains(KeyModifiers::ALT);
                if ctrl == alt {
                    return None;
                }
                KeyCode::Char(c)
            }
        }
    };
    Some(normalize(code, modifiers))
}

fn parse_color(text: &str) -> Option<Color> {
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 {
            return None;
        }
        let part = |from: usize| u8::from_str_radix(hex.get(from..from + 2)?, 16).ok();
        return Some(Color::Rgb(part(0)?, part(2)?, part(4)?));
    }
    Some(match text {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "white" => Color::White,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn defaults_cover_every_action_once_listed() {
        let config = Config::default();
        assert_eq!(config.action(&press(KeyCode::F(5), KeyModifiers::NONE)), Some(Action::Copy));
        assert_eq!(config.action(&press(KeyCode::F(5), KeyModifiers::CONTROL)), Some(Action::SortDate));
        assert_eq!(config.action(&press(KeyCode::Delete, KeyModifiers::NONE)), Some(Action::Delete));
        // Ctrl+A arrives as 'a' or 'A' depending on the terminal.
        let shifted = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        assert_eq!(config.action(&press(KeyCode::Char('A'), shifted)), Some(Action::MarkAll));
        assert_eq!(config.action(&press(KeyCode::Char('a'), KeyModifiers::NONE)), None);
        for (name, action, _) in ACTIONS {
            assert!(config.keys.values().any(|bound| *bound == action), "{name} has no key");
        }
    }

    #[test]
    fn the_file_changes_colours_and_keys() {
        let config = Config::parse(
            "# my setup\n[colors]\ncursor = Blue\nmarked = #ffaa00\n\n[keys]\nctrl+h = toggle-hidden\nf8 = none\nshift+f5 = copy-path\n",
        );
        assert!(config.problems.is_empty(), "{:?}", config.problems);
        assert_eq!(config.theme.cursor, Color::Blue);
        assert_eq!(config.theme.marked, Color::Rgb(0xff, 0xaa, 0x00));
        assert_eq!(config.theme.border, Theme::default().border);
        assert_eq!(config.action(&press(KeyCode::Char('h'), KeyModifiers::CONTROL)), Some(Action::ToggleHidden));
        assert_eq!(config.action(&press(KeyCode::F(8), KeyModifiers::NONE)), None);
        assert_eq!(config.action(&press(KeyCode::Delete, KeyModifiers::NONE)), Some(Action::Delete));
        assert_eq!(config.action(&press(KeyCode::F(5), KeyModifiers::SHIFT)), Some(Action::CopyPath));
    }

    #[test]
    fn bad_lines_are_reported_and_skipped() {
        let config = Config::parse(
            "[colors]\ncursor = sparkly\nnonsense\n[keys]\na = copy\nctrl+alt+a = copy\nf13 = copy\nf2 = fly\n[other]\nx = y\n",
        );
        assert_eq!(config.problems.len(), 7);
        assert!(config.problems[0].starts_with("config line 2"));
        assert_eq!(config.theme, Theme::default());
        assert_eq!(config.action(&press(KeyCode::F(2), KeyModifiers::NONE)), Some(Action::Properties));
    }
}
