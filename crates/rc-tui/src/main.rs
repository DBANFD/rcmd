//! Rust Command, terminal front end.
//!
//! Two file panes side by side in the style of Norton Commander. All file
//! system logic lives in `rc-core`; this crate only draws and handles keys.

use std::io;
use std::path::{Path, PathBuf};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::{DefaultTerminal, Frame};
use rc_core::meta::{self, Facts, Stream, Trust, Zone};
use rc_core::ops::{self, Control, OnExist};
use rc_core::state::{self, PaneState, State};
use rc_core::location::{local_user, Location, RemoteKey};
use rc_core::search::{self, Found};
use rc_core::remote::{self, Answers, Outcome as SignIn};
use rc_core::vfs;
use rc_core::{drives, read_dir, Entry, Nav, Pane, Request, Sort, SortKey};

mod archive_view;
mod config;
mod viewer;

use archive_view::{ArchiveView, Outcome};
use config::{Action, Config, Theme};
use std::sync::OnceLock;
use viewer::Viewer;

/// The colours in use, set once at start from the config file.
static THEME: OnceLock<Theme> = OnceLock::new();

fn theme() -> Theme {
    THEME.get().copied().unwrap_or_default()
}

fn main() -> io::Result<()> {
    let state_path = state::default_path();
    let saved = state_path.as_deref().map(State::load).unwrap_or_default();
    // Folders given on the command line win over the remembered ones.
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let config = Config::load();
    let _ = THEME.set(config.theme);
    let mut app = App::new(saved, &args, state_path, config);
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
    /// Results from small background lookups arrive here.
    bg_tx: Sender<Bg>,
    bg_rx: Receiver<Bg>,
    bg_pending: usize,
    /// A folder that is still being read for a pane, when it takes long.
    loading: [Option<Loading>; 2],
    /// Folder and its change time as last seen, to notice changes on disk.
    stamps: [Option<Stamp>; 2],
    last_check: Instant,
    check_running: bool,
    /// Folder sizes that were calculated on request, by full path.
    dir_sizes: HashMap<PathBuf, u64>,
    config: Config,
    /// A command typed at the command line, waiting to be run with the
    /// screen handed back to the terminal.
    pending_command: Option<(String, PathBuf)>,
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
    Properties(Box<Props>),
    Archive(Box<ArchiveView>),
    /// First contact with a server: show its key fingerprint and ask.
    TrustHost { visit: Visit, fingerprint: String },
    /// Plain FTP: nothing is encrypted. Ask before every connection.
    PlainFtp { visit: Visit },
    /// Ask for the password of the account on the server. Not echoed.
    Password { visit: Visit, value: String },
    /// Something the user has to read. Any key closes it.
    Message { title: String, text: String },
    /// Search hits. Enter goes to the selected one.
    Results { root: PathBuf, hits: Vec<PathBuf>, more: bool, selected: usize },
    /// Which form of the path goes to the clipboard.
    CopyPath { path: PathBuf },
    Help,
}

/// A folder read that did not finish at once.
struct Loading {
    request: Request,
    result: Receiver<io::Result<Vec<Entry>>>,
}

/// A folder and when it last changed.
type Stamp = (PathBuf, Option<SystemTime>);

/// How long a folder may take to read before the pane shows "loading"
/// and the keyboard is given back.
const LOAD_WAIT: Duration = Duration::from_millis(60);

/// How often the open folders are checked for changes on disk.
const REFRESH_EVERY: Duration = Duration::from_secs(2);

/// Most search hits kept and shown.
const SEARCH_LIMIT: usize = 5000;

/// What a background lookup sends back.
enum Bg {
    Stamps([Stamp; 2]),
    Found { root: PathBuf, found: Found },
    /// How a sign in went, with the server's start folder when it worked.
    SignedIn { visit: Visit, outcome: SignIn, home: Option<String> },
    /// The start of a file on a server, for the viewer.
    Bytes { name: String, result: Result<(Vec<u8>, u64), String> },
    /// Where a typed path leads, and whether it is a file.
    GoTo { index: usize, path: PathBuf, is_file: bool },
    DirSize { path: PathBuf, size: u64 },
    Trust { path: PathBuf, trust: Result<Trust, String> },
    Hash { path: PathBuf, hash: Result<String, String> },
    Equal { names: String, result: Result<bool, String> },
}

/// Everything the properties panel shows about one file or folder.
struct Props {
    path: PathBuf,
    facts: Facts,
    zone: Option<Zone>,
    streams: Vec<Stream>,
    /// Owner and signature, filled in when the lookup returns.
    trust: Option<Result<Trust, String>>,
    hash: Option<Result<String, String>>,
    hashing: bool,
}

/// A copy or move that is ready to run.
#[derive(Clone)]
struct Transfer {
    sources: Vec<PathBuf>,
    /// For one source the final path, for several the folder they go into.
    /// With a server involved it is always the folder.
    target: PathBuf,
    moving: bool,
    /// One side is on a server.
    remote: bool,
}

/// A folder on a server that a pane wants to show once signed in.
struct Visit {
    index: usize,
    key: RemoteKey,
    /// Path on the server; empty for the folder the server starts in.
    path: String,
    select: Option<String>,
    answers: Answers,
}

/// True for the address of a place on a server.
fn is_remote(path: &Path) -> bool {
    rc_core::location::is_remote_text(&path.to_string_lossy())
}

enum InputAction {
    Copy(Vec<PathBuf>),
    Move(Vec<PathBuf>),
    MakeDir,
    Search,
    /// Run the text as a command in the active folder.
    Run,
    /// Go to the typed path.
    GoTo,
}

struct DriveMenu {
    /// Pane the chosen drive is applied to.
    pane: usize,
    drives: Vec<PathBuf>,
    selected: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    /// Copy or move: counts files, Esc cancels.
    Transfer,
    /// The shell does it in one step, so it cannot be cancelled.
    Delete,
    Search,
}

struct Job {
    label: String,
    kind: JobKind,
    /// For a transfer with a server: what to offer again when the server
    /// reports that something is in the way.
    retry: Option<Transfer>,
    control: Arc<Control>,
    handle: JoinHandle<io::Result<()>>,
    started: Instant,
}

impl App {
    fn new(saved: State, args: &[PathBuf], state_path: Option<PathBuf>, config: Config) -> Self {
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
        let (bg_tx, bg_rx) = mpsc::channel();
        Self {
            bg_tx,
            bg_rx,
            bg_pending: 0,
            loading: [None, None],
            stamps: [None, None],
            last_check: Instant::now(),
            check_running: false,
            dir_sizes: HashMap::new(),
            panes: [pane(0), pane(1)],
            active: saved.active.min(1),
            page: 10,
            // Say so when part of the config file could not be used.
            status: match config.problems.as_slice() {
                [] => String::new(),
                [first, rest @ ..] => format!("Ignored {first} (and {} more)", rest.len()),
            },
            config,
            pending_command: None,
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
            let busy = self.job.is_some()
                || self.bg_pending > 0
                || self.loading.iter().any(Option::is_some);
            // Wake up often while something is running, and now and then
            // otherwise to notice folders that changed on disk.
            let wait = Duration::from_millis(if busy { 50 } else { 500 });
            if event::poll(wait)? {
                self.read_event()?;
            }
            self.finish_job_if_done();
            self.take_background_results();
            self.take_loaded_folders();
            self.check_for_changes();
            if let Some((command, dir)) = self.pending_command.take() {
                // Give the screen back to the terminal while it runs.
                ratatui::restore();
                run_command(&command, &dir);
                // A new terminal starts with empty buffers, so the next
                // draw paints the whole screen again.
                *terminal = ratatui::init();
                self.reload_panes();
            }
        }
        Ok(())
    }

    /// Take a pane somewhere. The folder is read on another thread; when
    /// it answers quickly the pane just changes, and when it is slow the
    /// pane says "loading" and the keyboard keeps working. `select` puts
    /// the cursor on a name once the folder is in.
    fn navigate(&mut self, index: usize, nav: Nav, select: Option<String>) {
        let Some(mut request) = self.panes[index].plan(nav) else { return };
        if select.is_some() {
            request.select = select;
        }
        match Location::parse(&request.dir, &local_user()) {
            Some(Location::Remote { key, path }) if remote::connected(&key).is_none() || path.is_empty() => {
                // Sign in first (or find out where the server starts us);
                // the visit continues when that is done.
                let visit = Visit { index, key, path, select: request.select, answers: Answers::default() };
                self.sign_in(visit);
                return;
            }
            None => {
                self.status = format!("{} is not a usable server address", request.dir.display());
                return;
            }
            _ => {}
        }
        let (tx, result) = mpsc::channel();
        let (dir, show_hidden) = (request.dir.clone(), request.show_hidden);
        thread::spawn(move || {
            // If nobody waits any more the result is simply dropped.
            let _ = tx.send(read_dir(&dir, show_hidden));
        });
        match result.recv_timeout(LOAD_WAIT) {
            Ok(listing) => self.show_loaded(index, request, listing),
            // Replaces an older slow read for the same pane, if any.
            Err(_) => self.loading[index] = Some(Loading { request, result }),
        }
    }

    /// Connect to the server of `visit` in the background.
    fn sign_in(&mut self, visit: Visit) {
        self.status = format!("Connecting to {}...", visit.key.url());
        self.spawn_background(move || {
            let outcome = match remote::connected(&visit.key) {
                Some(_) => SignIn::Connected,
                None => remote::connect(&visit.key, &visit.answers),
            };
            let home = remote::connected(&visit.key).and_then(|fs| fs.home().ok());
            Bg::SignedIn { visit, outcome, home }
        });
    }

    fn signed_in(&mut self, mut visit: Visit, outcome: SignIn, home: Option<String>) {
        self.status.clear();
        // Whatever was typed is not needed any more.
        visit.answers.password = None;
        match outcome {
            SignIn::Connected => {
                let path = if visit.path.is_empty() { home.unwrap_or_else(|| "/".into()) } else { visit.path };
                let dir = PathBuf::from(format!("{}{path}", visit.key.url()));
                self.navigate(visit.index, Nav::To(dir), visit.select);
            }
            SignIn::UnknownHost { fingerprint } => {
                self.dialog = Dialog::TrustHost { visit, fingerprint };
            }
            SignIn::PlainText => self.dialog = Dialog::PlainFtp { visit },
            SignIn::NeedPassword => self.dialog = Dialog::Password { visit, value: String::new() },
            SignIn::HostChanged { fingerprint } => {
                self.dialog = Dialog::Message {
                    title: "SERVER KEY CHANGED, NOT CONNECTING".into(),
                    text: format!(
                        "{} now shows a different key than the one on record:\n\n{fingerprint}\n\n\
                         Either the server was reinstalled, or someone is in between.\n\
                         rcmd will not connect. If the change is expected, remove the\n\
                         old line for this server from known_hosts and try again.",
                        visit.key.url()
                    ),
                };
            }
            SignIn::Failed(reason) => {
                self.status = format!("Could not connect to {}: {reason}", visit.key.url());
            }
        }
    }

    fn on_trust_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') => match std::mem::replace(&mut self.dialog, Dialog::None) {
                Dialog::TrustHost { mut visit, .. } => {
                    visit.answers.trust_host = true;
                    self.sign_in(visit);
                }
                Dialog::PlainFtp { mut visit } => {
                    visit.answers.accept_plain = true;
                    self.sign_in(visit);
                }
                _ => {}
            },
            KeyCode::Esc | KeyCode::Char('n') => self.dialog = Dialog::None,
            _ => {}
        }
    }

    fn on_password_key(&mut self, key: KeyEvent) {
        let Dialog::Password { value, .. } = &mut self.dialog else { return };
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Backspace => {
                value.pop();
            }
            KeyCode::Enter => {
                if let Dialog::Password { mut visit, value } = std::mem::replace(&mut self.dialog, Dialog::None) {
                    visit.answers.password = Some(value);
                    self.sign_in(visit);
                }
            }
            _ => {
                if let Some(c) = typed_char(&key) {
                    value.push(c);
                }
            }
        }
    }

    fn show_loaded(&mut self, index: usize, request: Request, listing: io::Result<Vec<Entry>>) {
        self.loading[index] = None;
        let pane = &mut self.panes[index];
        pane.apply(request, listing);
        if let Some(error) = pane.error.take() {
            self.status = error;
        }
    }

    fn take_loaded_folders(&mut self) {
        for index in 0..2 {
            let Some(loading) = &self.loading[index] else { continue };
            let listing = match loading.result.try_recv() {
                Ok(listing) => listing,
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::other("reading stopped")),
            };
            if let Some(Loading { request, .. }) = self.loading[index].take() {
                self.show_loaded(index, request, listing);
            }
        }
    }

    /// Every couple of seconds, look at the change time of both folders on
    /// a background thread and reload a pane whose folder changed. This
    /// notices files that were added, removed or renamed. A file that only
    /// changed its content does not change the folder; Ctrl+R shows that.
    fn check_for_changes(&mut self) {
        if self.check_running || self.job.is_some() || self.last_check.elapsed() < REFRESH_EVERY {
            return;
        }
        self.check_running = true;
        let dirs = [self.panes[0].cwd.clone(), self.panes[1].cwd.clone()];
        self.spawn_background(move || {
            Bg::Stamps(dirs.map(|dir| {
                let modified = std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
                (dir, modified)
            }))
        });
    }

    fn apply_stamps(&mut self, stamps: [Stamp; 2]) {
        self.check_running = false;
        self.last_check = Instant::now();
        for (index, stamp) in stamps.into_iter().enumerate() {
            let same_folder = self.panes[index].cwd == stamp.0;
            let changed = matches!(&self.stamps[index], Some(old) if old.0 == stamp.0 && old.1 != stamp.1);
            self.stamps[index] = Some(stamp);
            if same_folder && changed && self.loading[index].is_none() {
                self.navigate(index, Nav::Reload, None);
            }
        }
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
            if key.code == KeyCode::Esc && job.kind != JobKind::Delete {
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
            Dialog::Properties(_) => self.on_properties_key(key),
            Dialog::Results { .. } => self.on_results_key(key),
            Dialog::Archive(_) => self.on_archive_key(key),
            Dialog::TrustHost { .. } | Dialog::PlainFtp { .. } => self.on_trust_key(key),
            Dialog::Password { .. } => self.on_password_key(key),
            Dialog::Message { .. } => self.dialog = Dialog::None,
            Dialog::CopyPath { .. } => self.on_copy_path_key(key),
            Dialog::Help => self.dialog = Dialog::None,
        }
    }

    /// Run `work` on its own thread; its result comes back through
    /// `take_background_results`.
    fn spawn_background(&mut self, work: impl FnOnce() -> Bg + Send + 'static) {
        let tx = self.bg_tx.clone();
        self.bg_pending += 1;
        thread::spawn(move || {
            let _ = tx.send(work());
        });
    }

    fn take_background_results(&mut self) {
        while let Ok(result) = self.bg_rx.try_recv() {
            self.bg_pending = self.bg_pending.saturating_sub(1);
            match result {
                Bg::Stamps(stamps) => self.apply_stamps(stamps),
                Bg::SignedIn { visit, outcome, home } => self.signed_in(visit, outcome, home),
                Bg::Bytes { name, result } => match result {
                    Ok((bytes, total)) => {
                        self.status.clear();
                        self.dialog = Dialog::Viewer(Viewer::from_bytes(name, bytes, total));
                    }
                    Err(err) => self.status = format!("Could not read {name}: {err}"),
                },
                Bg::GoTo { index, path, is_file } => {
                    self.status.clear();
                    // For a file, show its folder with the cursor on it.
                    let parent = path.parent().filter(|_| is_file).map(Path::to_path_buf);
                    match (parent, path.file_name()) {
                        (Some(parent), Some(name)) => {
                            let name = name.to_string_lossy().into_owned();
                            self.navigate(index, Nav::To(parent), Some(name));
                        }
                        _ => self.navigate(index, Nav::To(path), None),
                    }
                }
                Bg::Found { root, found } => {
                    if found.hits.is_empty() {
                        self.status = "Nothing found.".into();
                    } else {
                        self.dialog = Dialog::Results {
                            root,
                            hits: found.hits,
                            more: found.more,
                            selected: 0,
                        };
                    }
                }
                Bg::DirSize { path, size } => {
                    self.dir_sizes.insert(path, size);
                }
                Bg::Equal { names, result } => {
                    self.status = match result {
                        Ok(true) => format!("{names}: identical"),
                        Ok(false) => format!("{names}: different"),
                        Err(err) => format!("{names}: {err}"),
                    };
                }
                // The panel may have been closed or moved on meanwhile.
                Bg::Trust { path, trust } => {
                    if let Dialog::Properties(props) = &mut self.dialog {
                        if props.path == path {
                            props.trust = Some(trust);
                        }
                    }
                }
                Bg::Hash { path, hash } => {
                    if let Dialog::Properties(props) = &mut self.dialog {
                        if props.path == path {
                            props.hash = Some(hash);
                            props.hashing = false;
                        }
                    }
                }
            }
        }
    }

    /// F2: facts about the entry under the cursor.
    fn show_properties(&mut self) {
        let Some(entry) = self.panes[self.active].selected_entry() else { return };
        let path = entry.path.clone();
        let facts = match meta::facts(&path) {
            Ok(facts) => facts,
            Err(err) => {
                self.status = format!("{}: {err}", entry.name);
                return;
            }
        };
        self.dialog = Dialog::Properties(Box::new(Props {
            zone: meta::zone(&path),
            streams: meta::streams(&path),
            facts,
            trust: None,
            hash: None,
            hashing: false,
            path: path.clone(),
        }));
        // Owner and signature take a moment, so they are looked up aside.
        self.spawn_background(move || Bg::Trust {
            trust: meta::trust(&path).map_err(|err| err.to_string()),
            path,
        });
    }

    fn on_properties_key(&mut self, key: KeyEvent) {
        let Dialog::Properties(props) = &mut self.dialog else { return };
        match key.code {
            KeyCode::Char('h') if !props.facts.is_dir && !props.hashing => {
                props.hashing = true;
                props.hash = None;
                let path = props.path.clone();
                self.spawn_background(move || Bg::Hash {
                    hash: ops::sha256_file(&path, &Control::default()).map_err(|err| err.to_string()),
                    path,
                });
            }
            KeyCode::Char('c') => {
                if let Some(Ok(hash)) = &props.hash {
                    let hash = hash.clone();
                    self.copy_text(&hash, "SHA-256");
                }
            }
            KeyCode::Char(_) => {}
            _ => self.dialog = Dialog::None,
        }
    }

    fn on_copy_path_key(&mut self, key: KeyEvent) {
        let Dialog::CopyPath { path } = &self.dialog else { return };
        let full = path.display().to_string();
        let text = match key.code {
            KeyCode::Char('p') | KeyCode::Enter => full,
            KeyCode::Char('q') => format!("\"{full}\""),
            KeyCode::Char('n') => path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(full),
            KeyCode::Char('f') => path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or(full),
            KeyCode::Esc => {
                self.dialog = Dialog::None;
                return;
            }
            _ => return,
        };
        self.dialog = Dialog::None;
        self.copy_text(&text, &text.clone());
    }

    /// Put `text` on the clipboard and say so in the status line.
    fn copy_text(&mut self, text: &str, what: &str) {
        self.status = match rc_core::clipboard::set_text(text) {
            Ok(()) => format!("Copied to the clipboard: {what}"),
            Err(err) => format!("Could not copy to the clipboard: {err}"),
        };
    }

    /// Alt+C: are the files under the two cursors the same?
    fn compare_selected(&mut self) {
        let file = |pane: &Pane| pane.selected_entry().filter(|e| !e.is_dir).map(|e| e.path.clone());
        let (Some(a), Some(b)) = (file(&self.panes[0]), file(&self.panes[1])) else {
            self.status = "Put the cursor on a file in each pane to compare them.".into();
            return;
        };
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let names = format!("{} and {}", name(&a), name(&b));
        self.status = format!("Comparing {names}...");
        self.spawn_background(move || Bg::Equal {
            result: ops::files_equal(&a, &b, &Control::default()).map_err(|err| err.to_string()),
            names,
        });
    }

    /// Work out the size of the folder under the cursor, in the background.
    fn measure_selected_folder(&mut self) {
        let Some(entry) = self.panes[self.active].selected_entry() else { return };
        if !entry.is_dir || is_remote(&entry.path) {
            return;
        }
        let path = entry.path.clone();
        self.spawn_background(move || Bg::DirSize {
            size: ops::dir_size(&path, &Control::default()),
            path,
        });
    }

    fn on_pane_key(&mut self, key: KeyEvent) {
        self.status.clear();
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain = !alt && !ctrl;
        let page = self.page.max(1) as isize;
        let pane = &mut self.panes[self.active];
        match key.code {
            // Movement and the basic keys are fixed.
            KeyCode::Tab => self.active = 1 - self.active,
            KeyCode::Up if plain => pane.move_by(-1),
            KeyCode::Down if plain => pane.move_by(1),
            KeyCode::PageUp if plain => pane.move_by(-page),
            KeyCode::PageDown if plain => pane.move_by(page),
            KeyCode::Home if plain => pane.select_first(),
            KeyCode::End if plain => pane.select_last(),
            // Backspace edits the filter first, and goes up when there is none.
            KeyCode::Backspace if !pane.filter().is_empty() => pane.pop_filter(),
            KeyCode::Backspace => self.navigate(self.active, Nav::Up, None),
            // Esc drops the filter first, then the marks.
            KeyCode::Esc if !pane.filter().is_empty() => pane.clear_filter(),
            KeyCode::Esc => pane.clear_marks(),
            KeyCode::Enter if plain => self.open_selected(),
            // Everything else comes from the key bindings, and what is not
            // bound is typed text.
            _ => match (self.config.action(&key), typed_char(&key)) {
                (Some(action), _) => self.perform(action),
                // Space marks, like Insert, unless a filter is being typed.
                // On a folder it also works out the folder's size.
                (None, Some(' ')) if pane.filter().is_empty() => {
                    self.measure_selected_folder();
                    let pane = &mut self.panes[self.active];
                    pane.toggle_mark();
                    pane.move_by(1);
                }
                // Any other typed character narrows the list.
                (None, Some(c)) => pane.push_filter(c),
                (None, None) => {}
            },
        }
        if let Some(error) = self.panes[self.active].error.take() {
            self.status = error;
        }
    }

    /// Carry out a bound action in the active pane.
    fn perform(&mut self, action: Action) {
        let pane = &mut self.panes[self.active];
        let local_only = matches!(
            action,
            Action::Properties | Action::CompareFiles | Action::Search | Action::CommandLine
        );
        if local_only && is_remote(&pane.cwd) {
            self.status = "That works on local folders only, not on a server yet.".into();
            return;
        }
        match action {
            Action::Help => self.dialog = Dialog::Help,
            Action::Properties => self.show_properties(),
            Action::View => self.view_selected(),
            Action::Copy => self.ask_copy_or_move(false),
            Action::Move => self.ask_copy_or_move(true),
            Action::MakeDir => self.ask("New folder".into(), InputAction::MakeDir),
            Action::Delete => {
                let paths = pane.targets();
                if !paths.is_empty() {
                    self.dialog = Dialog::ConfirmDelete { paths };
                }
            }
            Action::NextSort => pane.sort_by(pane.sort.key.next()),
            Action::ReverseSort => pane.reverse_sort(),
            Action::SortName => pane.sort_by(SortKey::Name),
            Action::SortExtension => pane.sort_by(SortKey::Extension),
            Action::SortDate => pane.sort_by(SortKey::Modified),
            Action::SortSize => pane.sort_by(SortKey::Size),
            Action::Quit => self.quit = true,
            Action::Back => self.navigate(self.active, Nav::Back, None),
            Action::Forward => self.navigate(self.active, Nav::Forward, None),
            Action::Bookmarks => self.dialog = Dialog::Bookmarks { selected: 0 },
            Action::Mark => {
                pane.toggle_mark();
                pane.move_by(1);
            }
            Action::MarkAll => pane.mark_all(),
            Action::Reload => self.navigate(self.active, Nav::Reload, None),
            Action::ToggleHidden => {
                pane.show_hidden = !pane.show_hidden;
                self.navigate(self.active, Nav::Reload, None);
            }
            Action::DriveLeft => self.open_drive_menu(0),
            Action::DriveRight => self.open_drive_menu(1),
            Action::CopyPath => {
                if let Some(entry) = pane.selected_entry() {
                    self.dialog = Dialog::CopyPath { path: entry.path.clone() };
                }
            }
            Action::CompareFiles => self.compare_selected(),
            Action::ComparePanes => self.compare_panes(),
            Action::Search => {
                let title = format!("Find by name below {} (* and ? allowed)", pane.cwd.display());
                self.ask(title, InputAction::Search);
            }
            Action::GoTo => {
                // Start from the current path so it can be edited.
                self.dialog = Dialog::Input {
                    title: "Go to (path, \\\\server\\share, sftp://, ftps://, ~ or %VAR%)".into(),
                    value: pane.cwd.display().to_string(),
                    action: InputAction::GoTo,
                };
            }
            Action::CommandLine => {
                let title = format!("Run in {}", pane.cwd.display());
                self.ask(title, InputAction::Run);
            }
        }
    }

    /// Go where the typed text points. Whether it is a file or a folder
    /// is looked up on a background thread, because a server that does
    /// not answer can take a long time to say so.
    fn go_to(&mut self, typed: &str, base: &Path) {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        let env = |name: &str| std::env::var(name).ok();
        let Some(path) = rc_core::location::resolve_typed(typed, base, home.as_deref(), env) else {
            return;
        };
        let index = self.active;
        self.status = format!("Going to {}...", path.display());
        self.spawn_background(move || Bg::GoTo { index, is_file: path.is_file(), path });
    }

    /// Open an empty one line text box.
    fn ask(&mut self, title: String, action: InputAction) {
        self.dialog = Dialog::Input { title, value: String::new(), action };
    }

    /// Enter: go into a folder, or open a file with its default program.
    fn open_selected(&mut self) {
        let Some(entry) = self.panes[self.active].selected_entry() else { return };
        if entry.is_dir {
            self.navigate(self.active, Nav::Enter, None);
            return;
        }
        if is_remote(&entry.path) {
            self.status = "On a server: F3 views the file, F5 copies it to the other pane.".into();
            return;
        }
        if rc_core::archive::is_archive(&entry.name) {
            match ArchiveView::open(&entry.path) {
                Ok(view) => self.dialog = Dialog::Archive(Box::new(view)),
                Err(err) => self.status = format!("Could not read {}: {err}", entry.name),
            }
            return;
        }
        self.status = match ops::open_default(&entry.path) {
            Ok(()) => format!("Opened {}", entry.name),
            Err(err) => format!("Could not open {}: {err}", entry.name),
        };
    }

    fn start_search(&mut self, pattern: String, root: PathBuf) {
        let tx = self.bg_tx.clone();
        self.bg_pending += 1;
        let label = format!("Search for {}", pattern.trim());
        self.start_job(label, JobKind::Search, move |control| {
            let found = search::find(&root, &pattern, control, SEARCH_LIMIT);
            let _ = tx.send(Bg::Found { root, found });
            Ok(())
        });
    }

    fn on_archive_key(&mut self, key: KeyEvent) {
        let Dialog::Archive(view) = &mut self.dialog else { return };
        match view.on_key(key) {
            Outcome::Stay => {}
            Outcome::Close => self.dialog = Dialog::None,
            Outcome::Message(text) => self.status = text,
            Outcome::View { name, bytes, total } => {
                self.dialog = Dialog::Viewer(Viewer::from_bytes(name, bytes, total));
            }
            Outcome::Extract { inside } => {
                // Unpack into the folder the other pane shows.
                let archive = view.path.clone();
                let dest = self.panes[1 - self.active].cwd.clone();
                let what = if inside.is_empty() { "everything".to_string() } else { inside.clone() };
                let label = format!("Unpack {what} to {}", dest.display());
                self.dialog = Dialog::None;
                self.start_job(label, JobKind::Transfer, move |control| {
                    rc_core::archive::extract(&archive, &inside, &dest, control).map(|_| ())
                });
            }
        }
    }

    fn on_results_key(&mut self, key: KeyEvent) {
        let Dialog::Results { hits, selected, .. } = &mut self.dialog else { return };
        let last = hits.len().saturating_sub(1);
        let page = self.page.max(1);
        match key.code {
            KeyCode::Esc => self.dialog = Dialog::None,
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(last),
            KeyCode::PageUp => *selected = selected.saturating_sub(page),
            KeyCode::PageDown => *selected = (*selected + page).min(last),
            KeyCode::Home => *selected = 0,
            KeyCode::End => *selected = last,
            KeyCode::Enter => {
                // Go to the folder the hit is in and put the cursor on it.
                let hit = hits[*selected].clone();
                self.dialog = Dialog::None;
                if let (Some(parent), Some(name)) = (hit.parent(), hit.file_name()) {
                    let name = name.to_string_lossy().into_owned();
                    self.navigate(self.active, Nav::To(parent.to_path_buf()), Some(name));
                }
            }
            _ => {}
        }
    }

    /// Alt+D: mark what differs between the two panes. A file is marked
    /// when the other side lacks it, has a different size, or has an older
    /// copy. A folder is marked when the other side lacks it.
    fn compare_panes(&mut self) {
        type Index = HashMap<String, (bool, u64, Option<SystemTime>)>;
        let index = |pane: &Pane| -> Index {
            pane.all_entries()
                .iter()
                .map(|e| (e.name.to_lowercase(), (e.is_dir, e.size, e.modified)))
                .collect()
        };
        let differs = |entry: &Entry, other: &Index| match other.get(&entry.name.to_lowercase()) {
            None => true,
            Some((is_dir, _, _)) if *is_dir || entry.is_dir => *is_dir != entry.is_dir,
            Some((_, size, _)) if *size != entry.size => true,
            // Same size: mark only the newer one. Two seconds of slack,
            // because some file systems store times that coarsely.
            Some((_, _, Some(theirs))) => entry
                .modified
                .and_then(|ours| ours.duration_since(*theirs).ok())
                .is_some_and(|ahead| ahead > Duration::from_secs(2)),
            Some(_) => false,
        };
        let (left, right) = (index(&self.panes[0]), index(&self.panes[1]));
        let marked_left = self.panes[0].mark_where(|e| differs(e, &right));
        let marked_right = self.panes[1].mark_where(|e| differs(e, &left));
        self.status = if marked_left + marked_right == 0 {
            "The two folders hold the same names, sizes and dates.".into()
        } else {
            format!(
                "Marked {marked_left} left and {marked_right} right: missing on the other side, different size, or newer."
            )
        };
    }

    /// F3: show the file under the cursor in the viewer.
    fn view_selected(&mut self) {
        let Some(entry) = self.panes[self.active].selected_entry() else { return };
        if entry.is_dir {
            self.status = "F3 shows files. Enter opens a folder.".into();
            return;
        }
        if is_remote(&entry.path) {
            // Fetch the start of the file in the background.
            let (path, name) = (entry.path.clone(), entry.path.display().to_string());
            self.status = format!("Reading {}...", entry.name);
            self.spawn_background(move || Bg::Bytes {
                result: vfs::read_start(&path, viewer::CAP).map_err(|err| err.to_string()),
                name,
            });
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
                    self.navigate(self.active, Nav::To(dir), None);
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
            InputAction::MakeDir if is_remote(&base) => {
                let label = format!("New folder {}", value.trim());
                self.start_job(label, JobKind::Delete, move |_| vfs::make_dir(&base, &value));
            }
            InputAction::MakeDir => match ops::make_dir(&base, &value) {
                Ok(path) => {
                    // Show it in both panes and put the cursor on it here.
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.navigate(1 - self.active, Nav::Reload, None);
                    self.navigate(self.active, Nav::Reload, name);
                }
                Err(err) => self.status = format!("New folder failed: {err}"),
            },
            InputAction::Search => self.start_search(value, base),
            InputAction::Run => self.pending_command = Some((value, base)),
            InputAction::GoTo => self.go_to(&value, &base),
            InputAction::Copy(sources) => self.start_transfer(sources, &value, &base, false),
            InputAction::Move(sources) => self.start_transfer(sources, &value, &base, true),
        }
    }

    /// Work out where a copy or move goes. One item may be given a new
    /// name; several items always go into an existing folder. When
    /// something is in the way, ask first.
    fn start_transfer(&mut self, sources: Vec<PathBuf>, typed: &str, base: &Path, moving: bool) {
        let text = typed.trim();
        if is_remote(base) || is_remote(Path::new(text)) {
            self.start_remote_transfer(sources, text, base, moving);
            return;
        }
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
        let transfer = Transfer { sources, target, moving, remote: false };
        if existing > 0 {
            self.dialog = Dialog::Conflict { transfer, existing };
        } else {
            self.run_transfer(transfer, OnExist::Fail);
        }
    }

    /// A copy or move where the source, the destination or both are on a
    /// server. The items always go into the destination folder under
    /// their own names, except that F6 with just a new name renames.
    fn start_remote_transfer(&mut self, sources: Vec<PathBuf>, text: &str, base: &Path, moving: bool) {
        let plain_name = !text.contains(['/', '\\']);
        if let ([source], true, true, true) = (sources.as_slice(), moving, plain_name, is_remote(base)) {
            let (source, new_name) = (source.clone(), text.to_string());
            let label = format!("Rename to {new_name}");
            self.start_job(label, JobKind::Delete, move |_| vfs::rename_in_place(&source, &new_name));
            return;
        }
        // A full local path or a server address is taken as typed;
        // anything else is a folder below the current one.
        let target = if is_remote(Path::new(text)) || Path::new(text).is_absolute() {
            PathBuf::from(text)
        } else {
            match Location::parse(base, &local_user()) {
                Some(place) => text.split(['/', '\\']).filter(|p| !p.is_empty()).fold(place, |at, part| at.join(part)).to_path(),
                None => return,
            }
        };
        self.run_transfer(Transfer { sources, target, moving, remote: true }, OnExist::Fail);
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
        if transfer.remote {
            let verb = if transfer.moving { "Move" } else { "Copy" };
            let label = format!("{verb} {} to {}", describe(&transfer.sources), transfer.target.display());
            let work = transfer.clone();
            self.start_job(label, JobKind::Transfer, move |control| {
                vfs::transfer(&work.sources, &work.target, work.moving, on_exist, control)
            });
            // Only the first try may come back with "already there".
            if let (Some(job), OnExist::Fail) = (&mut self.job, on_exist) {
                job.retry = Some(transfer);
            }
            self.panes[self.active].clear_marks();
            return;
        }
        let Transfer { sources, target, moving, .. } = transfer;
        let verb = if moving { "Move" } else { "Copy" };
        let label = match sources.len() {
            1 => format!("{verb} to {}", target.display()),
            count => format!("{verb} {count} items to {}", target.display()),
        };
        self.start_job(label, JobKind::Transfer, move |control| {
            // Count first, so the progress bar has something to measure
            // against. A move on one drive is a rename and stays at zero.
            control.set_bytes_total(ops::total_size(&sources, control));
            match (sources.as_slice(), moving) {
                ([src], false) => ops::copy_to(src, &target, on_exist, control),
                ([src], true) => ops::move_to(src, &target, on_exist, control),
                (many, false) => ops::copy_many(many, &target, on_exist, control),
                (many, true) => ops::move_many(many, &target, on_exist, control),
            }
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
                if paths.iter().any(|path| is_remote(path)) {
                    self.start_job(label, JobKind::Transfer, move |control| vfs::remove_paths(&paths, control));
                } else {
                    self.start_job(label, JobKind::Delete, move |_| ops::delete_to_trash(&paths));
                }
                self.panes[self.active].clear_marks();
            }
            KeyCode::Esc | KeyCode::Char('n') => self.dialog = Dialog::None,
            _ => {}
        }
    }

    fn start_job(
        &mut self,
        label: String,
        kind: JobKind,
        work: impl FnOnce(&Control) -> io::Result<()> + Send + 'static,
    ) {
        let control = Arc::new(Control::default());
        let worker = Arc::clone(&control);
        let handle = thread::spawn(move || work(&worker));
        self.job = Some(Job { label, kind, retry: None, control, handle, started: Instant::now() });
    }

    fn finish_job_if_done(&mut self) {
        if !self.job.as_ref().is_some_and(|job| job.handle.is_finished()) {
            return;
        }
        let Some(job) = self.job.take() else { return };
        let skipped = job.control.skipped();
        let kept = job.control.kept();
        let result = job.handle.join();
        // A server said something is in the way, before anything was
        // written: ask what to do, as for local copies.
        if let (Ok(Err(err)), Some(transfer)) = (&result, job.retry) {
            if err.kind() == io::ErrorKind::AlreadyExists {
                self.status = err.to_string();
                self.dialog = Dialog::Conflict { transfer, existing: 1 };
                return;
            }
        }
        self.status = match result {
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
        for index in 0..2 {
            self.navigate(index, Nav::Reload, None);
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
            self.navigate(index, Nav::To(drive), None);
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

        for (index, area) in [left, right].into_iter().enumerate() {
            let loading = self.loading[index].as_ref().map(|l| l.request.dir.as_path());
            draw_pane(frame, area, &self.panes[index], self.active == index, &self.dir_sizes, loading);
        }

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
            let text = match job.kind {
                JobKind::Transfer => format!(
                    "{}{} files done\n{}\n\nEsc cancels",
                    progress_lines(job.control.bytes(), job.started.elapsed()),
                    job.control.files_done(),
                    job.control.current()
                ),
                JobKind::Delete => "Working...".to_string(),
                JobKind::Search => "Searching...\n\nEsc stops and shows what was found".to_string(),
            };
            draw_box(frame, main, &job.label, &text);
            return;
        }
        let whole = frame.area();
        match &mut self.dialog {
            Dialog::None => {}
            Dialog::Viewer(viewer) => viewer.draw(frame, whole),
            Dialog::Help => draw_box(frame, main, "Keys (any key closes)", HELP),
            Dialog::Results { root, hits, more, selected } => {
                draw_results(frame, main, root, hits, *more, *selected);
            }
            Dialog::Archive(view) => view.draw(frame, main),
            Dialog::Properties(props) => {
                draw_box(frame, main, "Properties", &properties_text(props));
            }
            Dialog::CopyPath { path } => {
                let text = format!(
                    "{}\n\np  full path\nq  full path in quotes\nn  name only\nf  folder\nEsc  cancel",
                    path.display()
                );
                draw_box(frame, main, "Copy to the clipboard", &text);
            }
            Dialog::Conflict { transfer, existing } => {
                let what = match transfer.sources.len() {
                    _ if transfer.remote => {
                        format!("Something with the same name is already in {}.", transfer.target.display())
                    }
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
                let question = if paths.iter().any(|path| is_remote(path)) {
                    "DELETE FOR GOOD? A server has no recycle bin."
                } else {
                    "Move to the recycle bin?"
                };
                let text = format!(
                    "{}\n\n{question}\nEnter or y deletes, Esc or n cancels",
                    describe(paths)
                );
                draw_box(frame, main, "Delete", &text);
            }
            Dialog::TrustHost { visit, fingerprint } => {
                let text = format!(
                    "{} is not known yet. Its key fingerprint is\n\n{fingerprint}\n\n\
                     Check it against the server before you say yes.\n\
                     y  trust it and remember the key in known_hosts\n\
                     n  do not connect",
                    visit.key.url()
                );
                draw_box(frame, main, "Unknown server", &text);
            }
            Dialog::PlainFtp { visit } => {
                let text = format!(
                    "{} uses plain FTP.\n\n\
                     Your password and every file will travel unencrypted and can be\n\
                     read or changed by anyone on the way. Use ftps:// or sftp:// if\n\
                     the server offers it.\n\n\
                     y  connect anyway\n\
                     n  do not connect",
                    visit.key.url()
                );
                draw_box(frame, main, "NOT ENCRYPTED", &text);
            }
            Dialog::Password { visit, value } => {
                let text = format!(
                    "{}_\n\nNot saved anywhere. Enter signs in, Esc cancels",
                    "*".repeat(value.chars().count())
                );
                draw_box(frame, main, &format!("Password for {}", visit.key.url()), &text);
            }
            Dialog::Message { title, text } => {
                draw_box(frame, main, title, &format!("{text}\n\nAny key closes"));
            }
        }
    }
}

fn draw_pane(
    frame: &mut Frame,
    area: Rect,
    pane: &Pane,
    active: bool,
    dir_sizes: &HashMap<PathBuf, u64>,
    loading: Option<&Path>,
) {
    let border = if active {
        Style::new().fg(theme().border).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(theme().inactive)
    };
    let size = human_size(pane.shown_size());
    let count = if pane.filter().is_empty() {
        format!(" {} items, {size} ", pane.total())
    } else {
        format!(" {} of {} items, {size} ", pane.entries.len(), pane.total())
    };
    let mut block = Block::bordered()
        .border_style(border)
        .title(match loading {
            Some(dir) => format!(" {}  (loading {}...) ", pane.cwd.display(), dir.display()),
            None => format!(" {} ", pane.cwd.display()),
        })
        .title_bottom(Line::from(count).right_aligned());
    // Bottom left: what is typed in the filter and what is marked.
    let mut notes = Vec::new();
    if !pane.filter().is_empty() {
        notes.push(Span::styled(
            format!(" filter: {} ", pane.filter()),
            Style::new().fg(theme().cursor_text).bg(theme().marked),
        ));
    }
    if pane.marked_count() > 0 {
        notes.push(Span::styled(
            format!(" {} marked, {} ", pane.marked_count(), human_size(pane.marked_size())),
            Style::new().fg(theme().marked).add_modifier(Modifier::BOLD),
        ));
    }
    if !notes.is_empty() {
        block = block.title_bottom(Line::from(notes));
    }

    let rows = pane
        .entries
        .iter()
        .map(|entry| entry_row(entry, pane.is_marked(entry), dir_sizes.get(&entry.path).copied()));
    let widths = [Constraint::Min(10), Constraint::Length(9), Constraint::Length(16)];
    let header = Row::new(header_labels(pane.sort)).style(Style::new().fg(theme().header));
    let highlight = if active {
        Style::new().bg(theme().cursor).fg(theme().cursor_text)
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

fn entry_row(entry: &Entry, marked: bool, dir_size: Option<u64>) -> Row<'static> {
    let (name, style) = if entry.is_dir {
        (format!("{}/", entry.name), Style::new().fg(theme().folder).add_modifier(Modifier::BOLD))
    } else {
        (entry.name.clone(), Style::new())
    };
    let style = if marked {
        Style::new().fg(theme().marked).add_modifier(Modifier::BOLD)
    } else if entry.hidden {
        style.fg(theme().hidden)
    } else {
        style
    };
    let size = match (entry.is_dir, dir_size) {
        (true, Some(size)) => human_size(size),
        (true, None) => "<DIR>".to_string(),
        (false, _) => human_size(entry.size),
    };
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
        .highlight_style(Style::new().bg(theme().cursor).fg(theme().cursor_text));
    let mut state = ListState::default().with_selected(Some(menu.selected));
    frame.render_widget(Clear, area);
    frame.render_stateful_widget(list, area, &mut state);
}

/// The lines of the properties panel.
fn properties_text(props: &Props) -> String {
    let time = |t: Option<SystemTime>| t.map(format_time).unwrap_or_else(|| "unknown".into());
    let facts = &props.facts;
    let mut lines = vec![
        props.path.display().to_string(),
        String::new(),
        format!("Type        {}", if facts.is_dir { "folder" } else { "file" }),
    ];
    if !facts.is_dir {
        lines.push(format!("Size        {} ({} bytes)", human_size(facts.size), facts.size));
    }
    lines.push(format!("Modified    {}", time(facts.modified)));
    lines.push(format!("Created     {}", time(facts.created)));
    lines.push(format!("Accessed    {}", time(facts.accessed)));
    lines.push(format!("Attributes  {}", facts.attributes));

    match &props.trust {
        None => lines.push("Owner       looking up...".into()),
        Some(Err(err)) => lines.push(format!("Owner       not available ({err})")),
        Some(Ok(trust)) => {
            lines.push(format!("Owner       {}", or_unknown(&trust.owner)));
            if !facts.is_dir {
                lines.push(format!("Signature   {}", trust.signature_text()));
            }
        }
    }

    lines.push(String::new());
    match &props.zone {
        Some(zone) => {
            lines.push(format!("Downloaded  yes, zone {} ({})", zone.id, zone.name()));
            if let Some(host) = &zone.host {
                lines.push(format!("  from      {host}"));
            }
            if let Some(referrer) = &zone.referrer {
                lines.push(format!("  via       {referrer}"));
            }
        }
        None => lines.push("Downloaded  no Mark of the Web".into()),
    }
    if props.streams.is_empty() {
        lines.push("Streams     none".into());
    } else {
        lines.push(format!("Streams     {}", props.streams.len()));
        for stream in &props.streams {
            lines.push(format!("  {} ({} bytes)", stream.name, stream.size));
        }
    }

    if !facts.is_dir {
        lines.push(String::new());
        lines.push(match (&props.hash, props.hashing) {
            (_, true) => "SHA-256     working...".into(),
            (Some(Ok(hash)), _) => format!("SHA-256     {hash}"),
            (Some(Err(err)), _) => format!("SHA-256     failed: {err}"),
            (None, _) => "SHA-256     press h to calculate".into(),
        });
    }
    lines.push(String::new());
    lines.push(if matches!(props.hash, Some(Ok(_))) {
        "c copies the hash, Esc closes".into()
    } else {
        "Esc closes".into()
    });
    lines.join("\n")
}

fn or_unknown(text: &str) -> &str {
    if text.is_empty() {
        "unknown"
    } else {
        text
    }
}

const HELP: &str = "\
Tab           switch pane          Enter      open folder or file
Backspace     parent folder        Alt+Left   back, Alt+Right forward
typing        filter by name       Esc        clear filter, then marks
Insert/Space  mark and step down   Ctrl+A     mark all shown
F2            properties, hash     Ctrl+P     copy path
F3            view file            F4 in the viewer: text or hex
Alt+C         compare the two files under the cursors
Alt+D         mark what differs between the two panes
Alt+F7/Ctrl+F find by name below this folder
Ctrl+G        also takes sftp://, ftps:// or ftp://user@host/path
Ctrl+G        go to a typed path, also \\\\server\\share or \\\\server
Ctrl+O        run a command in this folder
Enter on a .zip browses it; F5 there unpacks to the other pane
Space on a folder also works out its size
F5            copy                 F6         move or rename
F7            new folder           F8/Delete  recycle bin
F9            next sort mode       Shift+F9   reverse sort
Ctrl+F3..F6   sort by name, extension, date, size
Ctrl+D        bookmarks            Alt+F1/F2  drive for left/right pane
Alt+H         hidden files         Ctrl+R     reload
F10/Ctrl+Q    quit";

fn draw_results(
    frame: &mut Frame,
    area: Rect,
    root: &Path,
    hits: &[PathBuf],
    more: bool,
    selected: usize,
) {
    let count = if more {
        format!(" first {} hits, there are more ", hits.len())
    } else {
        format!(" {} hits ", hits.len())
    };
    let block = Block::bordered()
        .border_style(Style::new().fg(theme().dialog))
        .title(format!(" Found below {} ", root.display()))
        .title_bottom(" Enter go there  Esc close ")
        .title_bottom(Line::from(count).right_aligned());
    // Show each hit as a path from the folder that was searched.
    let items = hits.iter().map(|hit| {
        ListItem::new(hit.strip_prefix(root).unwrap_or(hit).display().to_string())
    });
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().bg(theme().cursor).fg(theme().cursor_text));
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_widget(Clear, area);
    frame.render_stateful_widget(list, area, &mut state);
}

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
        .border_style(Style::new().fg(theme().dialog))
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
        .highlight_style(Style::new().bg(theme().cursor).fg(theme().cursor_text));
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
        .border_style(Style::new().fg(theme().dialog))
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
        ("F2", "Info"),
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
            Style::new().bg(theme().cursor).fg(theme().cursor_text),
        ));
        spans.push(Span::raw(" "));
    }
    Paragraph::new(Line::from(spans))
}

/// The shell call for a typed command line: `cmd.exe /C` on Windows with
/// the text passed on exactly as typed, `sh -c` elsewhere.
fn shell_command(command: &str, dir: &Path) -> std::process::Command {
    use std::process::Command;

    #[cfg(windows)]
    let mut shell = {
        use std::os::windows::process::CommandExt;
        let exe = std::env::var_os("ComSpec").unwrap_or_else(|| "C:\\Windows\\System32\\cmd.exe".into());
        let mut shell = Command::new(exe);
        shell.arg("/C").raw_arg(command);
        shell
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut shell = Command::new("sh");
        shell.arg("-c").arg(command);
        shell
    };
    shell.current_dir(dir);
    shell
}

/// Run a command line in `dir` with the terminal in its normal state, then
/// wait for Enter so the output can be read.
fn run_command(command: &str, dir: &Path) {
    use std::io::Write;

    println!("{}> {command}", dir.display());
    match shell_command(command, dir).status() {
        Ok(status) => println!("\n[{status}]"),
        Err(err) => println!("\nCould not start the command: {err}"),
    }
    print!("Press Enter to return to rcmd ");
    let _ = io::stdout().flush();
    let _ = io::stdin().read_line(&mut String::new());
}

/// The bar, percentage, amounts, speed and time left for a running copy.
/// Empty until the total is known, or when nothing is measured in bytes.
fn progress_lines((done, total): (u64, u64), elapsed: Duration) -> String {
    const WIDTH: usize = 40;
    if total == 0 {
        return String::new();
    }
    let done = done.min(total);
    let filled = (done as u128 * WIDTH as u128 / total as u128) as usize;
    let bar = format!("{}{}", "\u{2588}".repeat(filled), "\u{2591}".repeat(WIDTH - filled));
    let percent = done as u128 * 100 / total as u128;
    let mut line = format!("{bar} {percent:>3}%\n{} of {}", human_size(done), human_size(total));
    let seconds = elapsed.as_secs_f64();
    // Wait a moment before quoting a speed; the first second is noise.
    if seconds >= 1.0 && done > 0 {
        let speed = done as f64 / seconds;
        let left = ((total - done) as f64 / speed).ceil() as u64;
        line.push_str(&format!(", {}/s, about {} left", human_size(speed as u64), human_time(left)));
    }
    line.push('\n');
    line
}

/// Seconds as "45 s", "3 min 20 s" or "2 h 05 min".
fn human_time(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min {:02} s", seconds / 60, seconds % 60),
        _ => format!("{} h {:02} min", seconds / 3600, seconds % 3600 / 60),
    }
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
    fn properties_show_the_download_mark_and_streams() {
        use super::{properties_text, Props};
        use rc_core::meta::{Facts, Stream, Trust, Zone};
        let mut props = Props {
            path: "C:/Downloads/tool.exe".into(),
            facts: Facts {
                is_dir: false,
                size: 2048,
                created: None,
                modified: None,
                accessed: None,
                attributes: "archive".into(),
            },
            zone: Some(Zone { id: 3, referrer: None, host: Some("https://example.com/tool.exe".into()) }),
            streams: vec![Stream { name: "Zone.Identifier".into(), size: 60 }],
            trust: None,
            hash: None,
            hashing: false,
        };
        let text = properties_text(&props);
        assert!(text.contains("Size        2.0 K (2048 bytes)"));
        assert!(text.contains("Owner       looking up..."));
        assert!(text.contains("Downloaded  yes, zone 3 (internet)"));
        assert!(text.contains("  from      https://example.com/tool.exe"));
        assert!(text.contains("  Zone.Identifier (60 bytes)"));
        assert!(text.contains("press h to calculate"));

        props.trust = Some(Ok(Trust {
            owner: "PC\\user".into(),
            signature: "Valid".into(),
            signer: "Example Corp".into(),
        }));
        props.hash = Some(Ok("abc123".into()));
        let text = properties_text(&props);
        assert!(text.contains("Signature   valid, signed by Example Corp"));
        assert!(text.contains("SHA-256     abc123"));
        assert!(text.contains("c copies the hash"));
    }

    #[test]
    fn the_command_line_runs_in_the_given_folder() {
        let dir = std::env::temp_dir().join(format!("rcmd-shell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Quotes, a pipe-free redirect and && must reach the shell as typed.
        let output = super::shell_command("echo \"two words\" > made.txt && echo done", &dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("done"));
        let written = std::fs::read_to_string(dir.join("made.txt")).unwrap();
        assert!(written.contains("two words"), "{written:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_progress_bar_fills_with_the_bytes_done() {
        use super::{human_time, progress_lines};
        use std::time::Duration;
        assert_eq!(progress_lines((0, 0), Duration::from_secs(5)), "");
        let half = progress_lines((512 * 1024, 1024 * 1024), Duration::from_millis(200));
        let mut lines = half.lines();
        let bar = lines.next().unwrap();
        assert_eq!(bar.matches('\u{2588}').count(), 20);
        assert_eq!(bar.matches('\u{2591}').count(), 20);
        assert!(bar.ends_with(" 50%"));
        // Too early for a speed.
        assert_eq!(lines.next().unwrap(), "512.0 K of 1.0 M");

        let later = progress_lines((30 * 1024 * 1024, 120 * 1024 * 1024), Duration::from_secs(3));
        assert!(later.contains("30.0 M of 120.0 M, 10.0 M/s, about 9 s left"), "{later}");
        // More done than counted (files grew meanwhile) still reads 100%.
        assert!(progress_lines((200, 100), Duration::ZERO).contains("100%"));
        assert_eq!(human_time(59), "59 s");
        assert_eq!(human_time(200), "3 min 20 s");
        assert_eq!(human_time(7500), "2 h 05 min");
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 K");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 M");
    }
}
