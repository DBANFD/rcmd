//! Turning typed text into a place to go, and the rules for network
//! paths of the form `\\server\share`.

use std::path::{Path, PathBuf};

/// Work out which path the user meant by `text`, typed in the "go to" box.
///
/// - Quotes around the text are dropped, so a path pasted from "Copy as
///   path" works.
/// - `%NAME%` is replaced with the environment variable of that name.
/// - `~` at the start is the home folder.
/// - A relative path is taken from `base`.
///
/// `env` looks up a variable; None for empty text.
pub fn resolve_typed(
    text: &str,
    base: &Path,
    home: Option<&Path>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let text = text.trim();
    let text = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(text)
        .trim();
    if text.is_empty() {
        return None;
    }
    let text = expand_variables(text, env);

    if let Some(home) = home {
        if text == "~" {
            return Some(home.to_path_buf());
        }
        if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            return Some(home.join(rest));
        }
    }
    let path = Path::new(&text);
    // `\\server` is not absolute as far as the path rules go, but it is a
    // place of its own and must not be glued onto the current folder.
    let remote = is_remote_text(&text);
    if path.is_absolute() || remote || unc_server(&text).is_some() {
        Some(path.to_path_buf())
    } else {
        Some(base.join(path))
    }
}

/// Replace every `%NAME%` that names a known variable. Unknown names and
/// single percent signs are left as they are.
fn expand_variables(text: &str, env: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match (!name.is_empty()).then(|| env(name)).flatten() {
                    Some(value) => out.push_str(&value),
                    None => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The parts of a network path after the two leading slashes, or None
/// when `path` is not one. `\\?\` and `\\.\` device paths do not count.
fn unc_parts(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("\\\\").or_else(|| path.strip_prefix("//"))?;
    let parts: Vec<&str> = rest.split(['\\', '/']).filter(|part| !part.is_empty()).collect();
    match parts.first() {
        None | Some(&"?") | Some(&".") => None,
        Some(_) => Some(parts),
    }
}

/// For `\\server` alone (no share), the server name. This is the place
/// where the shares of a server are listed.
pub fn unc_server(path: &str) -> Option<&str> {
    match unc_parts(path)?.as_slice() {
        [server] => Some(server),
        _ => None,
    }
}

/// For the top of a share, `\\server\share`, its parent `\\server` and the
/// share name. Windows itself has no folder above a share, so "up" from
/// there needs this.
pub fn unc_share_parent(path: &str) -> Option<(String, &str)> {
    match unc_parts(path)?.as_slice() {
        [server, share] => Some((format!("\\\\{server}"), share)),
        _ => None,
    }
}

/// The kinds of remote place rcmd can show in a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    Sftp,
    /// FTP over TLS, asked for with AUTH TLS on the normal FTP port.
    Ftps,
    /// FTP with nothing encrypted.
    Ftp,
}

/// Every scheme, for recognising an address.
const SCHEMES: [Scheme; 3] = [Scheme::Sftp, Scheme::Ftps, Scheme::Ftp];

/// True when `text` is the address of a place on a server.
pub fn is_remote_text(text: &str) -> bool {
    scheme_of(text).is_some()
}

/// The scheme `text` starts with and the rest after `://`.
fn scheme_of(text: &str) -> Option<(Scheme, &str)> {
    SCHEMES.into_iter().find_map(|scheme| {
        let prefix = format!("{}://", scheme.name());
        let head = text.get(..prefix.len())?;
        head.eq_ignore_ascii_case(&prefix).then(|| (scheme, &text[prefix.len()..]))
    })
}

impl Scheme {
    pub fn name(self) -> &'static str {
        match self {
            Scheme::Sftp => "sftp",
            Scheme::Ftps => "ftps",
            Scheme::Ftp => "ftp",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Scheme::Sftp => 22,
            Scheme::Ftps | Scheme::Ftp => 21,
        }
    }
}

/// Which server, as whom. Two places with the same key share a connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteKey {
    pub scheme: Scheme,
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl RemoteKey {
    /// `sftp://user@host`, with the port when it is not the usual one.
    pub fn url(&self) -> String {
        let port = if self.port == self.scheme.default_port() {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        format!("{}://{}@{}{port}", self.scheme.name(), self.user, self.host)
    }
}

/// A place a pane can show: a folder on this computer, or a path on a
/// server. Remote places travel through the rest of the program as a path
/// that holds their address, `sftp://user@host/dir`, so this type is the
/// one spot that knows how to take such an address apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Local(PathBuf),
    Remote {
        key: RemoteKey,
        /// Absolute path on the server with `/` between the parts, or
        /// empty for "the folder the server starts in".
        path: String,
    },
}

impl Location {
    /// Read a path as a location. `default_user` is used when the address
    /// names no user. A remote address that cannot be understood (no host,
    /// bad port) is None.
    pub fn parse(path: &Path, default_user: &str) -> Option<Location> {
        let text = path.to_string_lossy();
        let Some((scheme, rest)) = scheme_of(&text) else {
            return Some(Location::Local(path.to_path_buf()));
        };
        // A path that went through Windows path code may carry backslashes.
        let rest = rest.replace('\\', "/");
        let (authority, remote_path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest.as_str(), ""),
        };
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((user, host)) if !user.is_empty() => (user.to_string(), host),
            Some((_, host)) => (default_user.to_string(), host),
            None => (default_user.to_string(), authority),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (host_port, scheme.default_port()),
        };
        if host.is_empty() || user.is_empty() {
            return None;
        }
        Some(Location::Remote {
            key: RemoteKey { scheme, user, host: host.to_lowercase(), port },
            path: clean_remote_path(remote_path),
        })
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Location::Remote { .. })
    }

    /// The location as the path the panes carry around.
    pub fn to_path(&self) -> PathBuf {
        match self {
            Location::Local(path) => path.clone(),
            Location::Remote { key, path } => PathBuf::from(format!("{}{path}", key.url())),
        }
    }

    /// One level up. None at the top of a server or of a local drive.
    pub fn parent(&self) -> Option<Location> {
        match self {
            Location::Local(path) => path.parent().map(|p| Location::Local(p.to_path_buf())),
            Location::Remote { key, path } => {
                let (parent, _) = path.rsplit_once('/')?;
                if path == "/" {
                    return None;
                }
                let parent = if parent.is_empty() { "/" } else { parent };
                Some(Location::Remote { key: key.clone(), path: parent.to_string() })
            }
        }
    }

    /// The last part of the path.
    pub fn name(&self) -> Option<String> {
        match self {
            Location::Local(path) => path.file_name().map(|n| n.to_string_lossy().into_owned()),
            Location::Remote { path, .. } => {
                path.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_string)
            }
        }
    }

    /// The entry called `name` inside this location.
    pub fn join(&self, name: &str) -> Location {
        match self {
            Location::Local(path) => Location::Local(path.join(name)),
            Location::Remote { key, path } => {
                Location::Remote { key: key.clone(), path: join_remote(path, name) }
            }
        }
    }
}

/// Join a remote folder and a name with exactly one slash between them.
pub fn join_remote(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// Collapse doubled slashes and drop a slash at the end; the top stays `/`.
fn clean_remote_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if path.is_empty() {
        String::new()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// The user name of whoever runs rcmd, for addresses that name none.
pub fn local_user() -> String {
    std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name.to_uppercase().as_str() {
            "TEMP" => Some("/var/tmp".into()),
            "USER" => Some("dan".into()),
            _ => None,
        }
    }

    #[test]
    fn typed_text_becomes_a_path() {
        let base = Path::new("/work/here");
        let home = Path::new("/home/dan");
        let go = |text: &str| resolve_typed(text, base, Some(home), env);

        assert_eq!(go("  "), None);
        assert_eq!(go("\"\""), None);
        assert_eq!(go("sub/folder"), Some(base.join("sub/folder")));
        assert_eq!(go("  \"sub folder\"  "), Some(base.join("sub folder")));
        assert_eq!(go(".."), Some(base.join("..")));
        assert_eq!(go("~"), Some(home.to_path_buf()));
        assert_eq!(go("~/docs"), Some(home.join("docs")));
        assert_eq!(go("~\\docs"), Some(home.join("docs")));
        // A name that merely starts with a tilde is a normal name.
        assert_eq!(go("~backup"), Some(base.join("~backup")));
        assert_eq!(go("%TEMP%/x"), Some(PathBuf::from("/var/tmp/x")));
        assert_eq!(go("%temp%/%USER%"), Some(PathBuf::from("/var/tmp/dan")));
        // Unknown variables and stray percent signs stay as typed.
        assert_eq!(go("100%"), Some(base.join("100%")));
        assert_eq!(go("%NOPE%/a%b"), Some(base.join("%NOPE%/a%b")));
        // A server is never joined onto the current folder.
        assert_eq!(go("\\\\nas"), Some(PathBuf::from("\\\\nas")));
        assert_eq!(resolve_typed("~", base, None, env), Some(base.join("~")));
    }

    #[test]
    fn network_paths_are_recognised() {
        assert_eq!(unc_server("\\\\nas"), Some("nas"));
        assert_eq!(unc_server("\\\\nas\\"), Some("nas"));
        assert_eq!(unc_server("//nas"), Some("nas"));
        assert_eq!(unc_server("\\\\nas\\media"), None);
        assert_eq!(unc_server("C:\\Users"), None);
        assert_eq!(unc_server("\\\\"), None);
        assert_eq!(unc_server("\\\\?\\C:"), None);
        assert_eq!(unc_server("\\\\."), None);

        assert_eq!(unc_share_parent("\\\\nas\\media"), Some(("\\\\nas".to_string(), "media")));
        assert_eq!(unc_share_parent("\\\\nas\\media\\"), Some(("\\\\nas".to_string(), "media")));
        assert_eq!(unc_share_parent("\\\\nas\\media\\films"), None);
        assert_eq!(unc_share_parent("\\\\nas"), None);
        assert_eq!(unc_share_parent("\\\\?\\C:\\x"), None);
        assert_eq!(unc_share_parent("D:\\media"), None);
    }

    #[test]
    fn remote_addresses_are_taken_apart_and_put_together() {
        let parse = |text: &str| Location::parse(Path::new(text), "me");
        assert_eq!(parse("/srv/data"), Some(Location::Local(PathBuf::from("/srv/data"))));

        let Some(Location::Remote { key, path }) = parse("SFTP://dan@Files.Example.com:2222/srv//data/") else {
            panic!("not remote");
        };
        assert_eq!((key.user.as_str(), key.host.as_str(), key.port), ("dan", "files.example.com", 2222));
        assert_eq!(path, "/srv/data");
        assert_eq!(key.url(), "sftp://dan@files.example.com:2222");

        // No user: ours. No path: where the server starts us.
        let home = parse("sftp://nas").unwrap();
        assert_eq!(home.to_path(), PathBuf::from("sftp://me@nas"));
        assert_eq!(home.parent(), None);
        assert_eq!(parse("sftp://"), None);
        assert_eq!(parse("sftp://nas:notaport/x"), None);

        let deep = parse("sftp://me@nas/a/b.txt").unwrap();
        assert_eq!(deep.name().as_deref(), Some("b.txt"));
        let a = deep.parent().unwrap();
        assert_eq!(a.to_path(), PathBuf::from("sftp://me@nas/a"));
        let top = a.parent().unwrap();
        assert_eq!(top.to_path(), PathBuf::from("sftp://me@nas/"));
        assert_eq!(top.parent(), None);
        assert_eq!(top.name(), None);
        assert_eq!(top.join("x").to_path(), PathBuf::from("sftp://me@nas/x"));
        assert_eq!(a.join("c d").to_path(), PathBuf::from("sftp://me@nas/a/c d"));
        // FTP addresses, with their own default port.
        let Some(Location::Remote { key, path }) = parse("FTPS://files.example.com/pub") else {
            panic!("not remote");
        };
        assert_eq!((key.scheme, key.port, path.as_str()), (Scheme::Ftps, 21, "/pub"));
        assert_eq!(key.url(), "ftps://me@files.example.com");
        assert_eq!(parse("ftp://anonymous@old.example.com:2121").unwrap().to_path(), PathBuf::from("ftp://anonymous@old.example.com:2121"));
        assert!(is_remote_text("ftp://x") && is_remote_text("Sftp://x") && !is_remote_text("ftpx://x"));
        assert!(!is_remote_text("C:\\ftp") && !is_remote_text("ftp:/x"));
        // What comes out can be read back in.
        assert_eq!(parse(&deep.to_path().to_string_lossy()), Some(deep));
    }
}
