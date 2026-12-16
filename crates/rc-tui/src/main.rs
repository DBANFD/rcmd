//! Rust Command, terminal front end.
//!
//! Two file panes side by side in the style of Norton Commander. All file
//! system logic lives in `rc-core`; this crate only draws and handles keys.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::{DefaultTerminal, Frame};
use rc_core::ops::{self, Control, OnExist};
use rc_core::state::{self, PaneState, State};
use rc_core::{drives, Entry, Pane, Sort, SortKey};

mod viewer;

use viewer::Viewer;

fn main() -> io::Result<()> {
    let state_path = state::default_path();
    let saved = state_path.as_deref().map(State::load).unwrap_or_default();
    // Folders given on the command line win over the remembered ones.
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let mut app = App::new(saved, &args, state_path);
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal);
    ratatui::restore();
    app.save_state();
    result
}

struct App {
    panes: [Pane; 2],
    /// Index of the pane that has the cursor.
    active: usize,
    /// Rows visible in a pane, updated on every draw. Used for PgUp/PgDn.
    page: usize,
    status: String,
    dialog: Dialog,
    /// A copy, move or delete running on a worker thread.
    job: Option<Job>,
    bookmarks: Vec<PathBuf>,
    /// Where folders, sort and bookmarks are remembered. None when no
    /// place for it could be found.
    state_path: Option<PathBuf>,
    quit: bool,
}

enum Dialog {
    None,
    Drive(DriveMenu),
    /// A one line text box. Enter runs `action` with the text.
    Input { title: String, value: String, action: InputAction },
    /// Enter deletes `paths`, Esc backs out.
    ConfirmDelete { paths: Vec<PathBuf> },
    /// Something is in the way of a copy or move: overwrite, skip, keep both?
    Conflict { transfer: Transfer, existing: usize },
    Viewer(Viewer),
    Bookmarks { selected: usize },
    Help,
}

/// A copy or move that is ready to run.
struct Transfer {
    sources: Vec<PathBuf>,
    /// For one source the final path, for several the folder they go into.
    target: PathBuf,
    moving: bool,
}

enum InputAction {
    Copy(Vec<PathBuf>),
    Move(Vec<PathBuf>),
    MakeDir,
}

struct DriveMenu {
    /// Pane the chosen drive is applied to.
    pane: usize,
    drives: Vec<PathBuf>,
    selected: usize,
}

struct Job {
    label: String,
    /// False for delete, which the shell does in one step.
    cancellable: bool,
    control: Arc<Control>,
    handle: JoinHandle<io::Result<()>>,
}

impl App {
    fn new(saved: State, args: &[PathBuf], state_path: Option<PathBuf>) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let pane = |index: usize| {
            let remembered: &PaneState = &saved.panes[index];
            let dir = args
                .get(index)
                .or(remembered.dir.as_ref())
                .filter(|dir| dir.is_dir())
                // A relative folder from the command line is made absolute.
                .map(|dir| std::path::absolute(dir).unwrap_or_else(|_| dir.clone()))
                .unwrap_or_else(|| cwd.clone());
            Pane::open(dir, remembered.sort, remembered.show_hidden)
        };
        Self {
            panes: [pane(0), pane(1)],
            active: saved.active.min(1),
            page: 10,
            status: String::new(),
            dialog: Dialog::None,
            job: None,
            bookmarks: saved.bookmarks,
            state_path,
            quit: false,
        }
    }

    /// Write folders, sort, hidden setting and bookmarks to the state file.
    fn save_state(&mut self) {
        let Some(path) = &self.state_path else { return };
        let pane = |pane: &Pane| PaneState {
            dir: Some(pane.cwd.clone()),
            sort: pane.sort,
            show_hidden: pane.show_hidden,
        };
        let state = State {
            panes: [pane(&self.panes[0]), pane(&self.panes[1])],
            active: self.active,
            bookmarks: self.bookmarks.clone(),
        };
        if let Err(err) = state.save(path) {
            self.status = format!("Could not save settings to {}: {err}", path.display());
        }
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        while !self.quit {
            terminal.draw(|frame| self.draw(frame))?;
            if self.job.is_some() {
                // Keep redrawing the progress box while the worker runs.
                if event::poll(Duration::from_millis(50))? {
                    self.read_event()?;
                }
                self.finish_job_if_done();
            } else {
                self.read_event()?;
            }
        }
        Ok(())
    }

    fn read_event(&mut self) -> io::Result<()> {
        // Windows reports key release too; act on press and repeat only.
        if let Event::Key(key) = event::read()? {
            if key.kind != KeyEventKind::Release {
                self.on_key(key);
            }
        }
        Ok(())
    }

    fn on_key(&mut self, key: KeyEvent) {
        if let Some(job) = &self.job {
            if key.code == KeyCode::Esc && job.cancellable {
                job.control.cancel();
            }
            return;
        }
        match self.dialog {
            Dialog::None => self.on_pane_key(key),
            Dialog::Drive(_) => self.on_drive_menu_key(key),
            Dialog::Input { .. } => self.on_input_key(key),
            Dialog::ConfirmDelete { .. } => self.on_confirm_key(key),
            Dialog::Conflict { .. } => self.on_conflict_key(key),
            Dialog::Bookmarks { .. } => self.on_bookmark_key(key),
            Dialog::Viewer(ref mut viewer) => {
                if viewer.on_key(key) {
                    self.dialog = Dialog::None;
                }
            }
            Dialog::Help => self.dialog = Dialog::None,
        }
    }

    fn on_pane_key(&mut self, key: KeyEvent) {
        self.status.clear();
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page = self.page.max(1) as isize;
        let pane = &mut self.panes[self.active];
        match key.code {
            KeyCode::F(1) if alt => self.open_drive_menu(0),
            KeyCode::F(2) if alt => self.open_drive_menu(1),
            KeyCode::F(1) => self.dialog = Dialog::Help,
            KeyCode::F(3) if !ctrl => self.view_selected(),
            KeyCode::Left if alt => {
                pane.back();
            }
            KeyCode::Right if alt => {
                pane.forward();
            }
            KeyCode::Char('d') if ctrl && !alt => self.dialog = Dialog::Bookmarks { selected: 0 },
            // Sort: Ctrl+F3 to Ctrl+F6 pick a mode (again to flip it), F9
            // steps to the next mode and Shift+F9 flips the direction.
            KeyCode::F(3) if ctrl => pane.sort_by(SortKey::Name),
            KeyCode::F(4) if ctrl => pane.sort_by(SortKey::Extension),
            KeyCode::F(5) if ctrl => pane.sort_by(SortKey::Modified),
            KeyCode::F(6) if ctrl => pane.sort_by(SortKey::Size),
            KeyCode::F(9) if shift => pane.reverse_sort(),
            KeyCode::F(9) => pane.sort_by(pane.sort.key.next()),
            KeyCode::F(10) => self.quit = true,
            KeyCode::Char('q') if ctrl && !alt => self.quit = true,
            KeyCode::Tab => self.active = 1 - self.active,
            KeyCode::Up => pane.move_by(-1),
            KeyCode::Down => pane.move_by(1),
            KeyCode::PageUp => pane.move_by(-page),
            KeyCode::PageDown => pane.move_by(page),
            KeyCode::Home => pane.select_first(),
            KeyCode::End => pane.select_last(),
            // Backspace edits the filter first, and goes up when there is none.
            KeyCode::Backspace if !pane.filter().is_empty() => pane.pop_filter(),
            KeyCode::Backspace => pane.go_up(),
            // Esc drops the filter first, then the marks.
            KeyCode::Esc if !pane.filter().is_empty() => pane.clear_filter(),
            KeyCode::Esc => pane.clear_marks(),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Insert => {
                pane.toggle_mark();
                pane.move_by(1);
            }
            KeyCode::Char('a') if ctrl && !alt => pane.mark_all(),
            KeyCode::Char('r') if ctrl && !alt => pane.reload(),
            KeyCode::Char('h') if alt && !ctrl => pane.toggle_hidden(),
            KeyCode::F(5) => self.ask_copy_or_move(false),
            KeyCode::F(6) => self.ask_copy_or_move(true),
            KeyCode::F(7) => {
                self.dialog = Dialog::Input {
                    title: "New folder".into(),
                    value: String::new(),
                    action: InputAction::MakeDir,
                };
            }
            KeyCode::F(8) | KeyCode::Delete => {
                let paths = pane.targets();
                if !paths.is_empty() {
                    self.dialog = Dialog::ConfirmDelete { paths };
                }
            }
            _ => match typed_char(&key) {
                // Space marks, like Insert, unless a filter is being typed.
                Some(' ') if pane.filter().is_empty() => {
                    pane.toggle_mark();
                    pane.move_by(1);
                }
                // Any other typed character narrows the list.
                Some(c) => pane.push_filter(c),
                None => {}
            },
        }
        if let Some(error) = self.panes[self.active].error.take() {
            self.status = error;
        }
    }

    /// Enter: go into a folder, or open a file with its default program.
    fn open_selected(&mut self) {
        let pane = &mut self.panes[self.active];
        if pane.enter() {
            return;
        }
        let Some(entry) = pane.selected_entry() else { return };
        self.status = match ops::open_default(&entry.path) {
            Ok(()) => format!("Opened {}", entry.name),
            Err(err) => format!("Could not open {}: {err}", entry.name),
        };
    }

    /// F3: show the file under the cursor in the viewer.
    fn view_selected(&mut self) {
        let Some(entry) = self.panes[self.active].selected_entry() else { return };
        if entry.is_dir {
            self.status = "F3 shows files. Enter opens a folder.".into();
            return;
        }
        match Viewer::open(&entry.path) {
            Ok(viewer) => self.dialog = Dialog::Viewer(viewer),
            Err(err) => self.status = format!("Could not read {}: {err}", entry.name),
        }
    }

    fn on_bookmark_key(&mut self, key: KeyEvent) {
        let Dialog::Bookmarks { selected } = &mut self.dialog else { return };
        let last = self.bookmarks.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(last),
            KeyCode::Enter => {
                if let Some(dir) = self.bookmarks.get(*selected).cloned() {
                    self.dialog = Dialog::None;
                    let pane = &mut self.panes[self.active];
                    pane.change_dir(dir);
                    self.status = pane.error.take().unwrap_or_default();
                }
            }
            KeyCode::Insert | KeyCode::Char('a') => {
                let here = self.panes[self.active].cwd.clone();
                if !self.bookmarks.contains(&here) {
                    self.bookmarks.push(here);
                    *selected = self.bookmarks.len() - 1;
                    self.save_state();
                }
            }
            KeyCode::Delete | KeyCode::Char('d') if *selected < self.bookmarks.len() => {
                self.bookmarks.remove(*selected);
                *selected = selected.saturating_sub(1);
                self.save_state();
            }
            _ => {}
        }
    }

    /// F5 and F6: ask where to, with the other pane's folder filled in.
    fn ask_copy_or_move(&mut self, moving: bool) {
        let sources = self.panes[self.active].targets();
        let what = match sources.as_slice() {
            [] => return,
            [one] => one
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            many => format!("{} items", many.len()),
        };
        let verb = match (moving, sources.len()) {
            (false, _) => "Copy",
            (true, 1) => "Move or rename",
            (true, _) => "Move",
        };
        self.dialog = Dialog::Input {
            title: format!("{verb} {what} to"),
            value: self.panes[1 - self.active].cwd.display().to_string(),
            action: if moving { InputAction::Move(sources) } else { InputAction::Copy(sources) },
        };
    }

    fn on_input_key(&mut self, key: KeyEvent) {
        let Dialog::Input { value, .. } = &mut self.dialog else { return };
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Backspace => {
                value.pop();
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => value.clear(),
            KeyCode::Enter => {
                let Dialog::Input { value, action, .. } =
                    std::mem::replace(&mut self.dialog, Dialog::None)
                else {
                    return;
                };
                self.submit_input(value, action);
            }
            _ => {
                if let Some(c) = typed_char(&key) {
                    value.push(c);
                }
            }
        }
    }

    fn submit_input(&mut self, value: String, action: InputAction) {
        if value.trim().is_empty() {
            return;
        }
        let base = self.panes[self.active].cwd.clone();
        match action {
            InputAction::MakeDir => match ops::make_dir(&base, &value) {
                Ok(path) => {
                    self.reload_panes();
                    if let Some(name) = path.file_name() {
                        self.panes[self.active].select_name(&name.to_string_lossy());
                    }
                }
                Err(err) => self.status = format!("New folder failed: {err}"),
            },
            InputAction::Copy(sources) => self.start_transfer(sources, &value, &base, false),
            InputAction::Move(sources) => self.start_transfer(sources, &value, &base, true),
        }
    }

    /// Work out where a copy or move goes. One item may be given a new
    /// name; several items always go into an existing folder. When
    /// something is in the way, ask first.
    fn start_transfer(&mut self, sources: Vec<PathBuf>, typed: &str, base: &Path, moving: bool) {
        let (target, existing) = if let [src] = sources.as_slice() {
            let target = ops::resolve_target(src, typed, base);
            let existing = usize::from(std::fs::symlink_metadata(&target).is_ok());
            (target, existing)
        } else {
            let typed = Path::new(typed.trim());
            let dest = if typed.is_absolute() { typed.to_path_buf() } else { base.join(typed) };
            let existing = ops::existing_targets(&sources, &dest);
            (dest, existing)
        };
        let transfer = Transfer { sources, target, moving };
        if existing > 0 {
            self.dialog = Dialog::Conflict { transfer, existing };
        } else {
            self.run_transfer(transfer, OnExist::Fail);
        }
    }

    fn on_conflict_key(&mut self, key: KeyEvent) {
        let on_exist = match key.code {
            KeyCode::Char('o') => OnExist::Overwrite,
            KeyCode::Char('s') => OnExist::Skip,
            KeyCode::Char('k') => OnExist::KeepBoth,
            KeyCode::Esc | KeyCode::Char('c') => {
                self.dialog = Dialog::None;
                return;
            }
            _ => return,
        };
        if let Dialog::Conflict { transfer, .. } = std::mem::replace(&mut self.dialog, Dialog::None) {
            self.run_transfer(transfer, on_exist);
        }
    }

    /// Start the copy or move on the worker thread.
    fn run_transfer(&mut self, transfer: Transfer, on_exist: OnExist) {
        let Transfer { sources, target, moving } = transfer;
        let verb = if moving { "Move" } else { "Copy" };
        let label = match sources.len() {
            1 => format!("{verb} to {}", target.display()),
            count => format!("{verb} {count} items to {}", target.display()),
        };
        self.start_job(label, true, move |control| match (sources.as_slice(), moving) {
            ([src], false) => ops::copy_to(src, &target, on_exist, control),
            ([src], true) => ops::move_to(src, &target, on_exist, control),
            (many, false) => ops::copy_many(many, &target, on_exist, control),
            (many, true) => ops::move_many(many, &target, on_exist, control),
        });
        self.panes[self.active].clear_marks();
    }

    fn on_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                let Dialog::ConfirmDelete { paths } =
                    std::mem::replace(&mut self.dialog, Dialog::None)
                else {
                    return;
                };
                let label = format!("Delete {}", describe(&paths));
                self.start_job(label, false, move |_| ops::delete_to_trash(&paths));
                self.panes[self.active].clear_marks();
            }
            KeyCode::Esc | KeyCode::Char('n') => self.dialog = Dialog::None,
            _ => {}
        }
    }

    fn start_job(
        &mut self,
        label: String,
        cancellable: bool,
        work: impl FnOnce(&Control) -> io::Result<()> + Send + 'static,
    ) {
        let control = Arc::new(Control::default());
        let worker = Arc::clone(&control);
        let handle = thread::spawn(move || work(&worker));
        self.job = Some(Job { label, cancellable, control, handle });
    }

    fn finish_job_if_done(&mut self) {
        if !self.job.as_ref().is_some_and(|job| job.handle.is_finished()) {
            return;
        }
        let Some(job) = self.job.take() else { return };
        let skipped = job.control.skipped();
        let kept = job.control.kept();
        self.status = match job.handle.join() {
            Ok(Ok(())) if skipped > 0 => {
                format!("{}: done, {skipped} links to folders were skipped", job.label)
            }
            Ok(Ok(())) if kept > 0 => {
                format!("{}: done, {kept} existing left alone", job.label)
            }
            Ok(Ok(())) => format!("{}: done", job.label),
            Ok(Err(err)) => format!("{}: {err}", job.label),
            Err(_) => format!("{}: the worker crashed", job.label),
        };
        self.reload_panes();
    }

    fn reload_panes(&mut self) {
        for pane in &mut self.panes {
            pane.reload();
        }
    }

    fn open_drive_menu(&mut self, pane: usize) {
        let drives = drives();
        let current = &self.panes[pane].cwd;
        let selected = drives.iter().position(|d| current.starts_with(d)).unwrap_or(0);
        self.dialog = Dialog::Drive(DriveMenu { pane, drives, selected });
    }

    fn on_drive_menu_key(&mut self, key: KeyEvent) {
        let Dialog::Drive(menu) = &mut self.dialog else { return };
        let last = menu.drives.len().saturating_sub(1);
        let index = menu.pane;
        let mut close = false;
        let mut chosen = None;
        match key.code {
            KeyCode::Esc => close = true,
            KeyCode::Up => menu.selected = menu.selected.saturating_sub(1),
            KeyCode::Down => menu.selected = (menu.selected + 1).min(last),
            KeyCode::Enter => chosen = menu.drives.get(menu.selected).cloned(),
            // Pressing a letter jumps straight to that drive.
            KeyCode::Char(c) => {
                let wanted = c.to_ascii_uppercase().to_string();
                chosen = menu
                    .drives
                    .iter()
                    .find(|d| d.to_string_lossy().starts_with(&wanted))
                    .cloned();
            }
            _ => {}
        }
        if let Some(drive) = chosen {
            close = true;
            self.active = index;
            let pane = &mut self.panes[index];
            pane.change_dir(drive);
            self.status = pane.error.take().unwrap_or_default();
        }
        if close {
            self.dialog = Dialog::None;
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [main, status, keys] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(main);

        // Two border rows and one header row are not list rows.
        self.page = main.height.saturating_sub(3) as usize;

        draw_pane(frame, left, &self.panes[0], self.active == 0);
        draw_pane(frame, right, &self.panes[1], self.active == 1);

        let status_text = if self.status.is_empty() {
            self.panes[self.active]
                .selected_entry()
                .map(|e| e.path.display().to_string())
                .unwrap_or_default()
        } else {
            self.status.clone()
        };
        frame.render_widget(Paragraph::new(status_text), status);
        frame.render_widget(key_bar(), keys);

        if let Some(job) = &self.job {
            let text = if job.cancellable {
                format!(
                    "{} files done\n{}\n\nEsc cancels",
                    job.control.files_done(),
                    job.control.current()
                )
            } else {
                "Working...".to_string()
            };
            draw_box(frame, main, &job.label, &text);
            return;
        }
        let whole = frame.area();
        match &mut self.dialog {
            Dialog::None => {}
            Dialog::Viewer(viewer) => viewer.draw(frame, whole),
            Dialog::Help => draw_box(frame, main, "Keys (any key closes)", HELP),
            Dialog::Conflict { transfer, existing } => {
                let what = match transfer.sources.len() {
                    1 => format!("{} already exists.", transfer.target.display()),
                    count => format!(
                        "{existing} of {count} items already exist in {}.",
                        transfer.target.display()
                    ),
                };
                let text = format!(
                    "{what}\n\no  Overwrite (folders are merged)\ns  Skip the existing\nk  Keep both, new name\nEsc  Cancel"
                );
                draw_box(frame, main, "Already there", &text);
            }
            Dialog::Bookmarks { selected } => {
                draw_bookmarks(frame, main, &self.bookmarks, *selected);
            }
            Dialog::Drive(menu) => {
                draw_drive_menu(frame, if menu.pane == 0 { left } else { right }, menu);
            }
            Dialog::Input { title, value, .. } => {
                let text = format!("{value}_\n\nEnter confirms, Esc cancels, Ctrl+U clears");
                draw_box(frame, main, title, &text);
            }
            Dialog::ConfirmDelete { paths } => {
                let text = format!(
                    "{}\n\nMove to the recycle bin?\nEnter or y deletes, Esc or n cancels",
                    describe(paths)
                );
                draw_box(frame, main, "Delete", &text);
            }
        }
    }
}

fn draw_pane(frame: &mut Frame, area: Rect, pane: &Pane, active: bool) {
    let border = if active {
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    let size = human_size(pane.shown_size());
    let count = if pane.filter().is_empty() {
        format!(" {} items, {size} ", pane.total())
    } else {
        format!(" {} of {} items, {size} ", pane.entries.len(), pane.total())
    };
    let mut block = Block::bordered()
        .border_style(border)
        .title(format!(" {} ", pane.cwd.display()))
        .title_bottom(Line::from(count).right_aligned());
    // Bottom left: what is typed in the filter and what is marked.
    let mut notes = Vec::new();
    if !pane.filter().is_empty() {
        notes.push(Span::styled(
            format!(" filter: {} ", pane.filter()),
            Style::new().fg(Color::Black).bg(Color::Yellow),
        ));
    }
    if pane.marked_count() > 0 {
        notes.push(Span::styled(
            format!(" {} marked, {} ", pane.marked_count(), human_size(pane.marked_size())),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    if !notes.is_empty() {
        block = block.title_bottom(Line::from(notes));
    }

    let rows = pane.entries.iter().map(|entry| entry_row(entry, pane.is_marked(entry)));
    let widths = [Constraint::Min(10), Constraint::Length(9), Constraint::Length(16)];
    let header = Row::new(header_labels(pane.sort)).style(Style::new().fg(Color::Yellow));
    let highlight = if active {
        Style::new().bg(Color::Cyan).fg(Color::Black)
    } else {
        Style::new().add_modifier(Modifier::UNDERLINED)
    };
    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(highlight);

    let mut state = TableState::default();
    if !pane.entries.is_empty() {
        state.select(Some(pane.selected));
    }
    frame.render_stateful_widget(table, area, &mut state);
}

/// Column titles, with an arrow on the column the pane is sorted by. The
/// arrow points up when the smallest, oldest or first value is on top.
fn header_labels(sort: Sort) -> [String; 3] {
    // Size and date put the largest and newest on top unless reversed.
    let top_is_lowest = match sort.key {
        SortKey::Name | SortKey::Extension => !sort.reverse,
        SortKey::Size | SortKey::Modified => sort.reverse,
    };
    let arrow = if top_is_lowest { "\u{25b2}" } else { "\u{25bc}" };
    let mut labels = ["Name".to_string(), "Size".to_string(), "Modified".to_string()];
    match sort.key {
        SortKey::Name => labels[0] = format!("Name {arrow}"),
        SortKey::Extension => labels[0] = format!("Name (by ext) {arrow}"),
        SortKey::Size => labels[1] = format!("Size {arrow}"),
        SortKey::Modified => labels[2] = format!("Modified {arrow}"),
    }
    labels
}

fn entry_row(entry: &Entry, marked: bool) -> Row<'static> {
    let (name, style) = if entry.is_dir {
        (format!("{}/", entry.name), Style::new().fg(Color::White).add_modifier(Modifier::BOLD))
    } else {
        (entry.name.clone(), Style::new())
    };
    let style = if marked {
        Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else if entry.hidden {
        style.fg(Color::DarkGray)
    } else {
        style
    };
    let size = if entry.is_dir { "<DIR>".to_string() } else { human_size(entry.size) };
    Row::new([
        Cell::from(name),
        Cell::from(Line::from(size).right_aligned()),
        Cell::from(entry.modified.map(format_time).unwrap_or_default()),
    ])
    .style(style)
}

fn draw_drive_menu(frame: &mut Frame, pane_area: Rect, menu: &DriveMenu) {
    let height = (menu.drives.len() as u16 + 2).min(pane_area.height);
    let width = 20.min(pane_area.width);
    let area = Rect {
        x: pane_area.x + (pane_area.width - width) / 2,
        y: pane_area.y + (pane_area.height - height) / 2,
        width,
        height,
    };
    let items = menu
        .drives
        .iter()
        .map(|d| ListItem::new(d.display().to_string()));
    let list = List::new(items)
        .block(Block::bordered().title(" Drive "))
        .highlight_style(Style::new().bg(Color::Cyan).fg(Color::Black));
    let mut state = ListState::default().with_selected(Some(menu.selected));
    frame.render_widget(Clear, area);
    frame.render_stateful_widget(list, area, &mut state);
}

const HELP: &str = "\
Tab           switch pane          Enter      open folder or file
Backspace     parent folder        Alt+Left   back, Alt+Right forward
typing        filter by name       Esc        clear filter, then marks
Insert/Space  mark and step down   Ctrl+A     mark all shown
F3            view file            F4 in the viewer: text or hex
F5            copy                 F6         move or rename
F7            new folder           F8/Delete  recycle bin
F9            next sort mode       Shift+F9   reverse sort
Ctrl+F3..F6   sort by name, extension, date, size
Ctrl+D        bookmarks            Alt+F1/F2  drive for left/right pane
Alt+H         hidden files         Ctrl+R     reload
F10/Ctrl+Q    quit";

fn draw_bookmarks(frame: &mut Frame, within: Rect, bookmarks: &[PathBuf], selected: usize) {
    let width = 70.min(within.width);
    let height = (bookmarks.len().max(1) as u16 + 2).min(within.height);
    let area = Rect {
        x: within.x + (within.width - width) / 2,
        y: within.y + (within.height - height) / 2,
        width,
        height,
    };
    let block = Block::bordered()
        .border_style(Style::new().fg(Color::Yellow))
        .title(" Bookmarks ")
        .title_bottom(" Enter go  a add this folder  d remove  Esc close ");
    frame.render_widget(Clear, area);
    if bookmarks.is_empty() {
        frame.render_widget(Paragraph::new("None yet. Press a to add this folder.").block(block), area);
        return;
    }
    let items = bookmarks.iter().map(|b| ListItem::new(b.display().to_string()));
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().bg(Color::Cyan).fg(Color::Black));
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, area, &mut state);
}

/// A centred box with a title and a few lines of text.
fn draw_box(frame: &mut Frame, within: Rect, title: &str, text: &str) {
    // Wide enough for the longest line, within what the screen allows.
    let longest = text.lines().map(|line| line.chars().count()).max().unwrap_or(0);
    let width = (longest as u16 + 4).clamp(40.min(within.width), within.width);
    let height = (text.lines().count() as u16 + 3).min(within.height);
    let area = Rect {
        x: within.x + (within.width - width) / 2,
        y: within.y + (within.height - height) / 2,
        width,
        height,
    };
    let block = Block::bordered()
        .border_style(Style::new().fg(Color::Yellow))
        .title(format!(" {title} "));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(text.to_string()).wrap(Wrap { trim: false }).block(block),
        area,
    );
}

fn key_bar() -> Paragraph<'static> {
    let keys = [
        ("F1", "Help"),
        ("F3", "View"),
        ("F5", "Copy"),
        ("F6", "Move"),
        ("F7", "MkDir"),
        ("F8", "Delete"),
        ("F9", "Sort"),
        ("F10", "Quit"),
    ];
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(key, Style::new().add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(
            format!(" {label} "),
            Style::new().bg(Color::Cyan).fg(Color::Black),
        ));
        spans.push(Span::raw(" "));
    }
    Paragraph::new(Line::from(spans))
}

/// The character a key press types, if it types one. Shift is fine, and
/// so is Ctrl together with Alt, which is how Windows reports AltGr (needed
/// for backslash and others on a Swedish keyboard). Ctrl or Alt alone is a
/// shortcut and types nothing.
fn typed_char(key: &KeyEvent) -> Option<char> {
    let KeyCode::Char(c) = key.code else { return None };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    (ctrl == alt).then_some(c)
}

/// One path in full, or a count with the first few names.
fn describe(paths: &[PathBuf]) -> String {
    if let [one] = paths {
        return one.display().to_string();
    }
    let names: Vec<String> = paths
        .iter()
        .take(5)
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    let more = if paths.len() > names.len() { ", ..." } else { "" };
    format!("{} items: {}{more}", paths.len(), names.join(", "))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn format_time(time: SystemTime) -> String {
    DateTime::<Local>::from(time).format("%Y-%m-%d %H:%M").to_string()
}

#[cfg(test)]
mod tests {
    use super::{human_size, typed_char};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn altgr_types_a_character_but_ctrl_or_alt_alone_does_not() {
        let key = |c, mods| KeyEvent::new(KeyCode::Char(c), mods);
        assert_eq!(typed_char(&key('a', KeyModifiers::NONE)), Some('a'));
        assert_eq!(typed_char(&key('A', KeyModifiers::SHIFT)), Some('A'));
        // Windows reports AltGr as Ctrl and Alt together.
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(typed_char(&key('\\', altgr)), Some('\\'));
        assert_eq!(typed_char(&key('a', KeyModifiers::CONTROL)), None);
        assert_eq!(typed_char(&key('h', KeyModifiers::ALT)), None);
        assert_eq!(typed_char(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), None);
    }

    #[test]
    fn the_sorted_column_gets_an_arrow() {
        use super::header_labels;
        use rc_core::{Sort, SortKey};
        let labels = |key, reverse| header_labels(Sort { key, reverse });
        assert_eq!(labels(SortKey::Name, false), ["Name \u{25b2}", "Size", "Modified"]);
        assert_eq!(labels(SortKey::Extension, true)[0], "Name (by ext) \u{25bc}");
        // Largest first is a down arrow, smallest first an up arrow.
        assert_eq!(labels(SortKey::Size, false)[1], "Size \u{25bc}");
        assert_eq!(labels(SortKey::Size, true)[1], "Size \u{25b2}");
        assert_eq!(labels(SortKey::Modified, false)[2], "Modified \u{25bc}");
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 K");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 M");
    }
}
