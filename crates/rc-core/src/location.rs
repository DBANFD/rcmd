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
    if path.is_absolute() || unc_server(&text).is_some() {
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
}
