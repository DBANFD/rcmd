//! The built in file viewer (F3): text or hex, read only.

use std::io;
use std::path::Path;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use rc_core::view::{self, Loaded, HEX_WIDTH};

/// How much of a file the viewer reads. Larger files show their start.
pub const CAP: usize = 4 * 1024 * 1024;

pub struct Viewer {
    name: String,
    loaded: Loaded,
    lines: Vec<String>,
    hex: bool,
    /// First row on screen.
    top: usize,
    /// Columns scrolled to the right, text mode only.
    left: usize,
    /// Rows that fit, updated on every draw.
    page: usize,
}

impl Viewer {
    pub fn open(path: &Path) -> io::Result<Self> {
        let loaded = view::load(path, CAP)?;
        let hex = view::looks_binary(&loaded.bytes);
        let lines = view::text_lines(&loaded.bytes);
        Ok(Self {
            name: path.display().to_string(),
            loaded,
            lines,
            hex,
            top: 0,
            left: 0,
            page: 20,
        })
    }

    /// Show bytes that are already in memory, such as a file read out of
    /// an archive. `total` is the full size when only the start was read.
    pub fn from_bytes(name: String, bytes: Vec<u8>, total: u64) -> Self {
        let hex = view::looks_binary(&bytes);
        let lines = view::text_lines(&bytes);
        Self { name, loaded: Loaded { bytes, total }, lines, hex, top: 0, left: 0, page: 20 }
    }

    fn rows(&self) -> usize {
        if self.hex {
            self.loaded.bytes.len().div_ceil(HEX_WIDTH)
        } else {
            self.lines.len()
        }
    }

    /// Handle a key. Returns true when the viewer should close.
    pub fn on_key(&mut self, key: KeyEvent) -> bool {
        let last_top = self.rows().saturating_sub(self.page.max(1));
        match key.code {
            KeyCode::Esc | KeyCode::F(3) | KeyCode::F(10) | KeyCode::Char('q') => return true,
            KeyCode::Up => self.top = self.top.saturating_sub(1),
            KeyCode::Down => self.top = (self.top + 1).min(last_top),
            KeyCode::PageUp => self.top = self.top.saturating_sub(self.page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.top = (self.top + self.page).min(last_top),
            KeyCode::Home => {
                self.top = 0;
                self.left = 0;
            }
            KeyCode::End => self.top = last_top,
            KeyCode::Left => self.left = self.left.saturating_sub(8),
            KeyCode::Right if !self.hex => self.left += 8,
            KeyCode::F(4) | KeyCode::Char('h') | KeyCode::Tab => {
                // Keep roughly the same place in the file when switching.
                self.hex = !self.hex;
                self.top = 0;
                self.left = 0;
            }
            _ => {}
        }
        false
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.page = area.height.saturating_sub(2) as usize;
        let mode = if self.hex { "hex" } else { "text" };
        let part = if self.loaded.truncated() {
            format!(", first {} MiB shown", self.loaded.bytes.len().div_ceil(1024 * 1024))
        } else {
            String::new()
        };
        let block = Block::bordered()
            .border_style(Style::new().fg(Color::Yellow))
            .title(format!(" {} ", self.name))
            .title_bottom(
                Line::from(format!(
                    " {mode}, {} bytes{part}, row {} of {} ",
                    self.loaded.total,
                    (self.top + 1).min(self.rows().max(1)),
                    self.rows()
                ))
                .right_aligned(),
            )
            .title_bottom(" F4 text/hex  arrows scroll  Esc close ");

        let visible: Vec<Line> = if self.hex {
            self.loaded
                .bytes
                .chunks(HEX_WIDTH)
                .enumerate()
                .skip(self.top)
                .take(self.page)
                .map(|(row, chunk)| Line::from(view::hex_line(row * HEX_WIDTH, chunk)))
                .collect()
        } else {
            self.lines
                .iter()
                .skip(self.top)
                .take(self.page)
                .map(|line| Line::from(line.chars().skip(self.left).collect::<String>()))
                .collect()
        };
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(visible).block(block), area);
    }
}
