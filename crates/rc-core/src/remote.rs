//! Servers: signing in, the connections that are open, and showing a
//! server folder in a pane. SFTP and FTP both sit behind this.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use crate::entry::{sort_entries, Entry, Sort};
use crate::location::{join_remote, RemoteKey, Scheme};
use crate::vfs::Fs;

/// What the person at the keyboard has agreed to or typed so far.
#[derive(Default, Clone)]
pub struct Answers {
    /// Yes to "this server is not known yet, trust its key?" (SFTP).
    pub trust_host: bool,
    /// Yes to "this connection is not encrypted, go on?" (plain FTP).
    pub accept_plain: bool,
    pub password: Option<String>,
}

/// How a connection attempt ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Connected,
    /// First contact with this server. Show the fingerprint and ask.
    UnknownHost { fingerprint: String },
    /// The server's key differs from the one on record. Never continue:
    /// this is what an attacker in the middle looks like.
    HostChanged { fingerprint: String },
    /// Plain FTP sends the password and every file readable to anyone on
    /// the way. Ask before each connection.
    PlainText,
    /// A password is needed to go on.
    NeedPassword,
    Failed(String),
}

type Pool = Mutex<HashMap<RemoteKey, Arc<dyn Fs>>>;

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(Pool::default)
}

/// The open connection for `key`, if there is one.
pub fn connected(key: &RemoteKey) -> Option<Arc<dyn Fs>> {
    pool().lock().ok()?.get(key).cloned()
}

/// Keep a signed in connection for later visits.
pub(crate) fn keep(key: &RemoteKey, fs: Arc<dyn Fs>) {
    if let Ok(mut open) = pool().lock() {
        open.insert(key.clone(), fs);
    }
}

/// Forget the connection, so the next visit signs in again.
pub fn disconnect(key: &RemoteKey) {
    if let Ok(mut open) = pool().lock() {
        open.remove(key);
    }
}

/// Connect and sign in. On success the connection is kept for `connected`.
pub fn connect(key: &RemoteKey, answers: &Answers) -> Outcome {
    match key.scheme {
        Scheme::Sftp => crate::sftp::connect(key, answers),
        Scheme::Ftps | Scheme::Ftp => crate::ftp::connect(key, answers),
    }
}

/// The content of a server folder as pane entries. An empty `path` means
/// the folder the server starts the user in.
pub fn list_entries(key: &RemoteKey, path: &str, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let fs = connected(key).ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotConnected, format!("not connected to {}", key.url()))
    })?;
    let dir = if path.is_empty() { fs.home()? } else { path.to_string() };
    let listed = fs.list(&dir).inspect_err(|err| {
        // A connection that broke is dropped so the next visit signs in
        // again. One that is merely busy or said no is kept.
        use io::ErrorKind::*;
        if matches!(err.kind(), ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | TimedOut | NotConnected) {
            disconnect(key);
        }
    })?;
    let mut entries: Vec<Entry> = listed
        .into_iter()
        .filter(|item| show_hidden || !item.name.starts_with('.'))
        .map(|item| Entry {
            path: PathBuf::from(format!("{}{}", key.url(), join_remote(&dir, &item.name))),
            hidden: item.name.starts_with('.'),
            name: item.name,
            is_dir: item.is_dir,
            is_symlink: item.is_link,
            size: item.size,
            modified: item.modified,
        })
        .collect();
    sort_entries(&mut entries, Sort::default());
    Ok(entries)
}
