//! SFTP: files on a server reached over SSH.
//!
//! Signing in follows what OpenSSH does: the server's key is checked
//! against `known_hosts` first, then the SSH agent is tried, then the
//! usual key files, and only then a password. Passwords are used for the
//! one connection attempt they were typed for and are never written
//! anywhere.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use ssh2::{CheckResult, ErrorCode, HashType, KnownHostFileKind, Session};

use crate::entry::{sort_entries, Entry, Sort};
use crate::location::{join_remote, RemoteKey};
use crate::vfs::{Fs, Listed};

/// How long to wait for a server to answer.
const TIMEOUT: Duration = Duration::from_secs(15);
/// SFTP status "no such file".
const NO_SUCH_FILE: i32 = 2;
/// The bits of a Unix mode that say "symbolic link".
const LINK_BITS: u32 = 0o120000;
const TYPE_BITS: u32 = 0o170000;

/// What the person at the keyboard has agreed to or typed so far.
#[derive(Default, Clone)]
pub struct Answers {
    /// Yes to "this server is not known yet, trust its key?".
    pub trust_host: bool,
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
    /// No key was accepted; the server takes passwords.
    NeedPassword,
    Failed(String),
}

/// The folder with keys and `known_hosts`: `~/.ssh`, or the folder named
/// in `RCMD_SSH_DIR`.
pub fn ssh_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("RCMD_SSH_DIR") {
        return Some(PathBuf::from(dir));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(".ssh"))
}

type Pool = Mutex<HashMap<RemoteKey, Arc<SftpFs>>>;

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(Pool::default)
}

/// The open connection for `key`, if there is one.
pub fn connected(key: &RemoteKey) -> Option<Arc<SftpFs>> {
    pool().lock().ok()?.get(key).cloned()
}

/// Forget the connection, so the next visit signs in again.
pub fn disconnect(key: &RemoteKey) {
    if let Ok(mut open) = pool().lock() {
        open.remove(key);
    }
}

fn not_connected(key: &RemoteKey) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, format!("not connected to {}", key.url()))
}

/// Connect and sign in. On success the connection is kept for `connected`.
pub fn connect(key: &RemoteKey, answers: &Answers) -> Outcome {
    match try_connect(key, answers) {
        Ok(outcome) => outcome,
        Err(err) => Outcome::Failed(err.to_string()),
    }
}

fn try_connect(key: &RemoteKey, answers: &Answers) -> io::Result<Outcome> {
    let address = (key.host.as_str(), key.port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the host name has no address"))?;
    let tcp = TcpStream::connect_timeout(&address, TIMEOUT)?;
    let mut session = Session::new()?;
    session.set_timeout(TIMEOUT.as_millis() as u32);
    session.set_tcp_stream(tcp);
    session.handshake()?;

    let ssh_dir = ssh_dir();
    if let Some(outcome) = check_host_key(&session, key, answers, ssh_dir.as_deref())? {
        return Ok(outcome);
    }

    // Keys first: the agent, then the usual files (without a passphrase;
    // protected keys work through the agent).
    let user = key.user.as_str();
    let _ = session.userauth_agent(user);
    if let Some(dir) = &ssh_dir {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let file = dir.join(name);
            if !session.authenticated() && file.is_file() {
                let _ = session.userauth_pubkey_file(user, None, &file, None);
            }
        }
    }
    if !session.authenticated() {
        match &answers.password {
            Some(password) => {
                if session.userauth_password(user, password).is_err() || !session.authenticated() {
                    return Ok(Outcome::Failed("the server did not accept the password".into()));
                }
            }
            None => {
                let takes_passwords = session
                    .auth_methods(user)
                    .map(|methods| methods.split(',').any(|m| m == "password"))
                    .unwrap_or(false);
                return Ok(if takes_passwords {
                    Outcome::NeedPassword
                } else {
                    Outcome::Failed("no key was accepted and the server does not take passwords".into())
                });
            }
        }
    }

    let sftp = session.sftp()?;
    let fs = Arc::new(SftpFs { key: key.clone(), sftp, _session: session });
    if let Ok(mut open) = pool().lock() {
        open.insert(key.clone(), fs);
    }
    Ok(Outcome::Connected)
}

/// Compare the server's key with `known_hosts`. None means "fine, go on".
fn check_host_key(
    session: &Session,
    key: &RemoteKey,
    answers: &Answers,
    ssh_dir: Option<&Path>,
) -> io::Result<Option<Outcome>> {
    let (host_key, key_type) = session
        .host_key()
        .ok_or_else(|| io::Error::other("the server sent no host key"))?;
    let fingerprint = session
        .host_key_hash(HashType::Sha256)
        .map(|hash| format!("SHA256:{}", base64(hash)))
        .unwrap_or_else(|| "unknown".into());

    let mut known = session.known_hosts()?;
    let file = ssh_dir.map(|dir| dir.join("known_hosts"));
    if let Some(file) = &file {
        // A missing file just means no server is known yet.
        let _ = known.read_file(file, KnownHostFileKind::OpenSSH);
    }
    match known.check_port(&key.host, key.port, host_key) {
        CheckResult::Match => Ok(None),
        CheckResult::Mismatch => Ok(Some(Outcome::HostChanged { fingerprint })),
        CheckResult::Failure => Err(io::Error::other("could not check the server's key")),
        CheckResult::NotFound if !answers.trust_host => Ok(Some(Outcome::UnknownHost { fingerprint })),
        CheckResult::NotFound => {
            // Remember the key, the same way `ssh` does after "yes".
            let Some(file) = file else { return Ok(None) };
            let name = if key.port == 22 { key.host.clone() } else { format!("[{}]:{}", key.host, key.port) };
            known.add(&name, host_key, "added by rcmd", key_type.into())?;
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            known.write_file(&file, KnownHostFileKind::OpenSSH)?;
            Ok(None)
        }
    }
}

/// Base64 without padding, as OpenSSH prints fingerprints.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let group = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for index in 0..=chunk.len() {
            out.push(ALPHABET[(bits >> (18 - 6 * index) & 63) as usize] as char);
        }
    }
    out
}

/// One signed in SFTP connection.
pub struct SftpFs {
    key: RemoteKey,
    sftp: ssh2::Sftp,
    /// Kept so the connection stays open as long as `sftp` is used.
    _session: Session,
}

impl SftpFs {
    /// The folder the server puts this user in at sign in.
    pub fn home(&self) -> io::Result<String> {
        let home = self.sftp.realpath(Path::new("."))?;
        Ok(home.to_string_lossy().replace('\\', "/"))
    }

    fn listed(&self, path: &str, name: String, stat: &ssh2::FileStat) -> Listed {
        let is_link = stat.perm.is_some_and(|mode| mode & TYPE_BITS == LINK_BITS);
        // For a link, ask what it points at so a link to a folder can be
        // entered. A dangling link counts as a file.
        let is_dir = if is_link {
            self.sftp.stat(Path::new(path)).map(|target| target.is_dir()).unwrap_or(false)
        } else {
            stat.is_dir()
        };
        Listed {
            name,
            is_dir,
            is_link,
            size: if is_dir { 0 } else { stat.size.unwrap_or(0) },
            modified: stat.mtime.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
        }
    }
}

impl Fs for SftpFs {
    fn list(&self, dir: &str) -> io::Result<Vec<Listed>> {
        let mut found = Vec::new();
        for (path, stat) in self.sftp.readdir(Path::new(dir))? {
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            let full = join_remote(dir, &name);
            found.push(self.listed(&full, name, &stat));
        }
        Ok(found)
    }

    fn stat(&self, path: &str) -> io::Result<Option<Listed>> {
        match self.sftp.lstat(Path::new(path)) {
            Ok(stat) => Ok(Some(self.listed(path, String::new(), &stat))),
            Err(err) if err.code() == ErrorCode::SFTP(NO_SUCH_FILE) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn read(&self, path: &str) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(self.sftp.open(Path::new(path))?))
    }

    fn write(&self, path: &str) -> io::Result<Box<dyn Write + Send>> {
        Ok(Box::new(self.sftp.create(Path::new(path))?))
    }

    fn mkdir(&self, path: &str) -> io::Result<()> {
        Ok(self.sftp.mkdir(Path::new(path), 0o755)?)
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        Ok(self.sftp.unlink(Path::new(path))?)
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        Ok(self.sftp.rmdir(Path::new(path))?)
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        Ok(self.sftp.rename(Path::new(from), Path::new(to), None)?)
    }

    fn same_place(&self, other: &dyn Fs) -> bool {
        other.identity() == self.identity()
    }

    fn identity(&self) -> String {
        self.key.url()
    }
}

/// The content of a remote folder as pane entries. An empty `path` means
/// the folder the server starts the user in.
pub fn list_entries(key: &RemoteKey, path: &str, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let fs = connected(key).ok_or_else(|| not_connected(key))?;
    let dir = if path.is_empty() { fs.home()? } else { path.to_string() };
    let listed = fs.list(&dir).inspect_err(|err| {
        // A broken connection is dropped so the next visit signs in again.
        if err.kind() != io::ErrorKind::NotFound && err.kind() != io::ErrorKind::PermissionDenied {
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

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn fingerprints_use_unpadded_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg");
        assert_eq!(base64(b"fo"), "Zm8");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xfb, 0xff]), "+/8");
    }
}
