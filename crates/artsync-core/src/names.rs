//! Showing file names. On Linux, a name may contain anything but `/` and NUL, e.g. line
//! breaks or bytes that are not valid UTF-8.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Shows a path in one line and so that different paths always look different. Ordinary
/// paths are unchanged. Others are put in quotes with escapes: `"a\nb"`, `"caf\xe9"`.
pub fn show(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    if let Ok(s) = std::str::from_utf8(bytes)
        // A path with a quote could otherwise be mistaken for a quoted one.
        && !s.chars().any(|c| c == '"' || is_deceptive(c))
    {
        return s.to_owned();
    }
    let mut out = String::from('"');
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                c if is_deceptive(c) => out.extend(c.escape_default()),
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out.push('"');
    out
}

/// Shows a text, e.g. a command, in one line and with nothing hidden in it.
pub fn visible(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if is_deceptive(c) && c != '\t' {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Breaks the line, is invisible or changes the direction of the text around it.
fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn different_paths_look_different() {
        let s = |b: &[u8]| show(Path::new(OsStr::from_bytes(b)));
        assert_eq!(s("Bücher/a b\\n.txt".as_bytes()), "Bücher/a b\\n.txt");
        assert_eq!(s(b"a\nb"), r#""a\nb""#);
        assert_eq!(s(br"a\nb"), r"a\nb");
        assert_eq!(s(br#""a\nb""#), r#""\"a\\nb\"""#);
        assert_eq!(s(b"caf\xe9"), r#""caf\xe9""#);
        assert_eq!(s(b"caf\xe8"), r#""caf\xe8""#);
        assert_eq!(s("caf\u{fffd}".as_bytes()), "caf\u{fffd}");
        assert_eq!(s("a\u{202e}b".as_bytes()), r#""a\u{202e}b""#);
    }
}
