//! Reading a file for the built in viewer.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Bytes per row in the hex view.
pub const HEX_WIDTH: usize = 16;

/// The start of a file, as much as fits under the cap.
#[derive(Debug)]
pub struct Loaded {
    pub bytes: Vec<u8>,
    /// Size of the whole file on disk.
    pub total: u64,
}

impl Loaded {
    /// True when the file is larger than what was read.
    pub fn truncated(&self) -> bool {
        (self.bytes.len() as u64) < self.total
    }
}

/// Read at most `cap` bytes from the start of `path`.
pub fn load(path: &Path, cap: usize) -> io::Result<Loaded> {
    let file = File::open(path)?;
    let total = file.metadata()?.len();
    let mut bytes = Vec::new();
    file.take(cap as u64).read_to_end(&mut bytes)?;
    Ok(Loaded { bytes, total })
}

/// A rough test for "this is not text": a UTF-16 mark means text, and
/// otherwise a zero byte near the start means binary.
pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// Decode bytes to lines for the text view. Handles UTF-8 with or without
/// a byte order mark and UTF-16 with one. Bad sequences become the
/// replacement character. Control characters are replaced with a dot so
/// nothing in a file can send commands to the terminal, and tabs become
/// spaces.
pub fn text_lines(bytes: &[u8]) -> Vec<String> {
    let text = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        utf16(rest, u16::from_le_bytes)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        utf16(rest, u16::from_be_bytes)
    } else {
        let rest = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        String::from_utf8_lossy(rest).into_owned()
    };
    text.lines().map(clean_line).collect()
}

fn utf16(bytes: &[u8], read: fn([u8; 2]) -> u16) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| read([pair[0], pair[1]])).collect();
    String::from_utf16_lossy(&units)
}

fn clean_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() => out.push('.'),
            c => out.push(c),
        }
    }
    out
}

/// One row of the hex view: offset, sixteen bytes in hex, and the same
/// bytes as printable ASCII.
pub fn hex_line(offset: usize, chunk: &[u8]) -> String {
    let mut hex = String::with_capacity(HEX_WIDTH * 3 + 1);
    for index in 0..HEX_WIDTH {
        if index == HEX_WIDTH / 2 {
            hex.push(' ');
        }
        match chunk.get(index) {
            Some(byte) => hex.push_str(&format!("{byte:02x} ")),
            None => hex.push_str("   "),
        }
    }
    let ascii: String = chunk
        .iter()
        .map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' })
        .collect();
    format!("{offset:08x}  {hex} {ascii}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_stops_at_the_cap() {
        let path = std::env::temp_dir().join(format!("rc-view-{}.bin", std::process::id()));
        std::fs::write(&path, vec![7u8; 100]).unwrap();
        let part = load(&path, 10).unwrap();
        assert_eq!(part.bytes.len(), 10);
        assert_eq!(part.total, 100);
        assert!(part.truncated());
        assert!(!load(&path, 1000).unwrap().truncated());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn text_is_decoded_and_made_safe() {
        assert_eq!(text_lines(b"one\r\ntwo\n"), ["one", "two"]);
        assert_eq!(text_lines(b"\xEF\xBB\xBFbom"), ["bom"]);
        // UTF-16 little endian with a mark, as Windows tools write it.
        let utf16le = [0xFF, 0xFE, b'h', 0, b'i', 0, b'\n', 0, 0xE5, 0, 0];
        assert_eq!(text_lines(&utf16le), ["hi", "\u{e5}"]);
        // An escape sequence must not reach the terminal as one.
        assert_eq!(text_lines(b"a\tb\x1b[2Jc"), ["a    b.[2Jc"]);
        assert!(!looks_binary(&utf16le));
        assert!(!looks_binary(b"plain text"));
        assert!(looks_binary(b"MZ\x90\x00\x03"));
    }

    #[test]
    fn hex_rows_line_up() {
        let full = hex_line(16, b"ABCDEFGHIJKLMNOP");
        assert_eq!(
            full,
            "00000010  41 42 43 44 45 46 47 48  49 4a 4b 4c 4d 4e 4f 50  ABCDEFGHIJKLMNOP"
        );
        let short = hex_line(0, &[0x00, 0x7f, b'z']);
        assert_eq!(short.len(), full.len() - 13);
        assert!(short.ends_with("..z"));
    }
}
