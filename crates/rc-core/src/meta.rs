//! Facts about a file for the properties panel: times, attributes, the
//! Mark of the Web, alternate data streams, owner and signature.

use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

#[derive(Debug, Clone)]
pub struct Facts {
    pub is_dir: bool,
    pub size: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    /// Windows attributes in words, or the Unix mode.
    pub attributes: String,
}

pub fn facts(path: &Path) -> io::Result<Facts> {
    let meta = fs::symlink_metadata(path)?;
    Ok(Facts {
        is_dir: meta.is_dir(),
        size: meta.len(),
        created: meta.created().ok(),
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
        attributes: attributes(&meta),
    })
}

#[cfg(windows)]
fn attributes(meta: &fs::Metadata) -> String {
    use std::os::windows::fs::MetadataExt;
    const NAMES: [(u32, &str); 9] = [
        (0x1, "read only"),
        (0x2, "hidden"),
        (0x4, "system"),
        (0x20, "archive"),
        (0x100, "temporary"),
        (0x400, "link or junction"),
        (0x800, "compressed"),
        (0x1000, "offline"),
        (0x4000, "encrypted"),
    ];
    let bits = meta.file_attributes();
    let words: Vec<&str> = NAMES
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if words.is_empty() {
        "none".to_string()
    } else {
        words.join(", ")
    }
}

#[cfg(unix)]
fn attributes(meta: &fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    format!("mode {:o}", meta.permissions().mode() & 0o7777)
}

/// The Mark of the Web: what Windows recorded when a file was downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    pub id: u32,
    pub referrer: Option<String>,
    pub host: Option<String>,
}

impl Zone {
    pub fn name(&self) -> &'static str {
        match self.id {
            0 => "this computer",
            1 => "local intranet",
            2 => "trusted sites",
            3 => "internet",
            4 => "restricted sites",
            _ => "unknown zone",
        }
    }
}

/// Parse the text of a `Zone.Identifier` stream.
pub fn parse_zone(text: &str) -> Option<Zone> {
    let value = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case(key))
            .map(|(_, value)| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    Some(Zone {
        id: value("ZoneId")?.parse().ok()?,
        referrer: value("ReferrerUrl"),
        host: value("HostUrl"),
    })
}

/// The Mark of the Web on `path`, when it has one. NTFS only.
pub fn zone(path: &Path) -> Option<Zone> {
    if !cfg!(windows) {
        return None;
    }
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    // The stream is small text; a wrong or huge one is not worth reading.
    let bytes = fs::read(stream).ok().filter(|b| b.len() < 64 * 1024)?;
    parse_zone(&String::from_utf8_lossy(&bytes))
}

/// An alternate data stream: extra content attached to a file under a
/// name, invisible in Explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    pub name: String,
    pub size: u64,
}

/// The alternate data streams of `path`, without the normal content.
#[cfg(windows)]
pub fn streams(path: &Path) -> Vec<Stream> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA,
    };

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut found = Vec::new();
    // SAFETY: `data` is a valid buffer of the type the call fills in, and
    // the handle is closed before returning.
    unsafe {
        let mut data: WIN32_FIND_STREAM_DATA = std::mem::zeroed();
        let handle = FindFirstStreamW(
            wide.as_ptr(),
            FindStreamInfoStandard,
            (&mut data as *mut WIN32_FIND_STREAM_DATA).cast(),
            0,
        );
        if handle == INVALID_HANDLE_VALUE {
            return found;
        }
        loop {
            let len = data.cStreamName.iter().position(|&c| c == 0).unwrap_or(0);
            let raw = String::from_utf16_lossy(&data.cStreamName[..len]);
            // Names look like ":Zone.Identifier:$DATA"; "::$DATA" is the
            // normal content of the file.
            let name = stream_name(&raw);
            if !name.is_empty() {
                found.push(Stream { name: name.to_string(), size: data.StreamSize.max(0) as u64 });
            }
            if FindNextStreamW(handle, (&mut data as *mut WIN32_FIND_STREAM_DATA).cast()) == 0 {
                break;
            }
        }
        FindClose(handle);
    }
    found
}

/// Turn the name Windows reports, like `:Zone.Identifier:$DATA`, into the
/// plain stream name. The normal content, `::$DATA`, gives an empty name.
#[cfg_attr(not(windows), allow(dead_code))]
fn stream_name(raw: &str) -> &str {
    let raw = raw.strip_suffix(":$DATA").unwrap_or(raw);
    raw.strip_prefix(':').unwrap_or(raw)
}

#[cfg(not(windows))]
pub fn streams(_path: &Path) -> Vec<Stream> {
    Vec::new()
}

/// Owner and code signature, which take a moment to look up.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Trust {
    pub owner: String,
    /// For files: "Valid", "NotSigned", "HashMismatch" and so on.
    pub signature: String,
    pub signer: String,
}

impl Trust {
    /// The signature status in plain words.
    pub fn signature_text(&self) -> String {
        let by = if self.signer.is_empty() {
            String::new()
        } else {
            format!(" by {}", self.signer)
        };
        match self.signature.as_str() {
            "Valid" => format!("valid, signed{by}"),
            "NotSigned" => "not signed".to_string(),
            // What Windows answers for file types that cannot be signed.
            "UnknownError" if self.signer.is_empty() => {
                "none (this kind of file cannot carry a signature)".to_string()
            }
            "HashMismatch" => format!("INVALID, the file changed after it was signed{by}"),
            "NotTrusted" => format!("signed{by}, but the signer is not trusted here"),
            "" => "unknown".to_string(),
            other => format!("{other}{by}"),
        }
    }
}

/// Ask Windows for the owner and, for a file, the Authenticode signature.
///
/// This runs Windows PowerShell, which also understands catalog signed
/// system files. The path travels in an environment variable and is used
/// with -LiteralPath, so nothing in a file name is run as a command.
#[cfg(windows)]
pub fn trust(path: &Path) -> io::Result<Trust> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = "$p=$env:RCMD_PATH;\
        try{(Get-Acl -LiteralPath $p).Owner}catch{''};\
        if(Test-Path -LiteralPath $p -PathType Leaf){\
        $s=Get-AuthenticodeSignature -LiteralPath $p;[string]$s.Status;\
        if($s.SignerCertificate){$s.SignerCertificate.GetNameInfo('SimpleName',$false)}else{''}}";

    // Use the copy in the Windows folder, not whatever is first on PATH.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let exe = Path::new(&root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let output = Command::new(exe)
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("RCMD_PATH", path)
        // When rcmd is started from PowerShell 7 this variable points at
        // its modules, which Windows PowerShell cannot load. Without it
        // Windows PowerShell falls back to its own.
        .env_remove("PSModulePath")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines().map(|line| line.trim().to_string());
    Ok(Trust {
        owner: lines.next().unwrap_or_default(),
        signature: lines.next().unwrap_or_default(),
        signer: lines.next().unwrap_or_default(),
    })
}

#[cfg(not(windows))]
pub fn trust(_path: &Path) -> io::Result<Trust> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "owner and signature are Windows only"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_text_is_parsed() {
        let text = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://example.com/page\r\nHostUrl=https://example.com/file.zip\r\n";
        let zone = parse_zone(text).unwrap();
        assert_eq!(zone.id, 3);
        assert_eq!(zone.name(), "internet");
        assert_eq!(zone.referrer.as_deref(), Some("https://example.com/page"));
        assert_eq!(zone.host.as_deref(), Some("https://example.com/file.zip"));

        let bare = parse_zone("[ZoneTransfer]\nZoneId=1\n").unwrap();
        assert_eq!((bare.id, bare.referrer, bare.host), (1, None, None));
        assert_eq!(parse_zone("nothing useful"), None);
        assert_eq!(parse_zone("ZoneId=abc"), None);
    }

    #[test]
    fn signature_status_reads_as_plain_words() {
        let trust = |signature: &str, signer: &str| Trust {
            owner: String::new(),
            signature: signature.into(),
            signer: signer.into(),
        };
        assert_eq!(trust("Valid", "Example Corp").signature_text(), "valid, signed by Example Corp");
        assert_eq!(trust("NotSigned", "").signature_text(), "not signed");
        assert!(trust("UnknownError", "").signature_text().starts_with("none"));
        assert!(trust("HashMismatch", "Example Corp").signature_text().starts_with("INVALID"));
        assert_eq!(trust("", "").signature_text(), "unknown");
    }

    #[test]
    fn stream_names_are_cleaned() {
        assert_eq!(stream_name("::$DATA"), "");
        assert_eq!(stream_name(":Zone.Identifier:$DATA"), "Zone.Identifier");
        assert_eq!(stream_name(":hidden.note:$DATA"), "hidden.note");
    }

    #[test]
    fn facts_describe_a_file() {
        let path = std::env::temp_dir().join(format!("rc-meta-{}.txt", std::process::id()));
        fs::write(&path, b"12345").unwrap();
        let facts = facts(&path).unwrap();
        assert!(!facts.is_dir);
        assert_eq!(facts.size, 5);
        assert!(facts.modified.is_some());
        assert!(!facts.attributes.is_empty());
        fs::remove_file(&path).unwrap();
    }
}
