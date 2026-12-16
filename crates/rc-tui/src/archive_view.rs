//! Browsing a zip file: a list of what is inside, one folder at a time.

use std::io;
use std::path::{Path, PathBuf};

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState};
use ratatui::Frame;
use rc_core::archive::{self, Item};

use crate::viewer::CAP;
use crate::{human_size, theme};

pub struct ArchiveView {
    pub path: PathBuf,
    items: Vec<Item>,
    /// Folder inside the archive that is shown, empty for the top.
    folder: String,
    rows: Vec<Item>,
    selected: usize,
}

/// What the app should do after a key press in the archive view.
pub enum Outcome {
    Stay,
    Close,
    Message(String),
    /// Show a stored file in the viewer.
    View { name: String, bytes: Vec<u8>, total: u64 },
    /// Unpack a stored file or folder; empty text means everything.
    Extract { inside: String },
}

impl ArchiveView {
    pub fn open(path: &Path) -> io::Result<Self> {
        let items = archive::list(path)?;
        let rows = archive::children(&items, "");
        Ok(Self { path: path.to_path_buf(), items, folder: String::new(), rows, selected: 0 })
    }

    fn show(&mut self, folder: String, select: Option<&str>) {
        self.rows = archive::children(&self.items, &folder);
        self.selected = select
            .and_then(|name| self.rows.iter().position(|row| row.name == name))
            .unwrap_or(0);
        self.folder = folder;
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Outcome {
        let last = self.rows.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::F(10) => return Outcome::Close,
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(last),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(last),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::Backspace | KeyCode::Left => {
                if self.folder.is_empty() {
                    return Outcome::Close;
                }
                // Up one level, with the cursor on the folder we left.
                let left = self.folder.clone();
                let parent = left.rsplit_once('/').map_or("", |(parent, _)| parent).to_string();
                self.show(parent, Some(&left));
            }
            KeyCode::Enter | KeyCode::F(3) | KeyCode::Right => {
                let Some(row) = self.rows.get(self.selected).cloned() else { return Outcome::Stay };
                if row.is_dir {
                    self.show(row.name, None);
                    return Outcome::Stay;
                }
                return match archive::read_file(&self.path, &row.name, CAP) {
                    Ok(bytes) => Outcome::View {
                        name: format!("{} : {}", self.path.display(), row.name),
                        bytes,
                        total: row.size,
                    },
                    Err(err) => Outcome::Message(format!("Could not read {}: {err}", row.name)),
                };
            }
            KeyCode::F(5) => {
                if let Some(row) = self.rows.get(self.selected) {
                    return Outcome::Extract { inside: row.name.clone() };
                }
            }
            KeyCode::Char('a') => return Outcome::Extract { inside: String::new() },
            _ => {}
        }
        Outcome::Stay
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let place = if self.folder.is_empty() { String::new() } else { format!(" : {}", self.folder) };
        let block = Block::bordered()
            .border_style(Style::new().fg(theme().dialog))
            .title(format!(" {}{place} ", self.path.display()))
            .title_bottom(" Enter open  Backspace up  F5 unpack this  a unpack all  Esc close ")
            .title_bottom(Line::from(format!(" {} stored ", self.items.len())).right_aligned());
        let width = area.width.saturating_sub(4) as usize;
        let items = self.rows.iter().map(|row| {
            let name = row.name.rsplit('/').next().unwrap_or(&row.name);
            let (label, size) = if row.is_dir {
                (format!("{name}/"), "<DIR>".to_string())
            } else {
                (name.to_string(), human_size(row.size))
            };
            let room = width.saturating_sub(size.len() + 1);
            let shown: String = label.chars().take(room).collect();
            ListItem::new(format!("{shown:<room$} {size}"))
        });
        let list = List::new(items)
            .block(block)
            .highlight_style(Style::new().bg(theme().cursor).fg(theme().cursor_text));
        let mut state = ListState::default().with_selected(Some(self.selected));
        frame.render_widget(Clear, area);
        frame.render_stateful_widget(list, area, &mut state);
    }
}
