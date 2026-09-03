//! Shell-quoting for suggestions (U15).
//!
//! If xc prints something in backticks it must parse. Paths that need no
//! quoting stay bare so the common case stays clean; the rest get
//! single quotes with the standard `'\''` escape on Unix (`"…"` with `\"`
//! on Windows). A relative path starting with `-` would parse as flags no
//! matter how it is quoted — quoting happens after the shell, flag parsing
//! after that — so it gains a `./` prefix, which names the same file.
//!
//! Non-UTF-8 names cannot be spelled by any shell word. They render with
//! `\xNN` escapes so the terminal stays intact, and `unpastable_note` says
//! so next to the suggestion instead of printing a command that silently
//! names the wrong file.

use std::path::Path;

/// Quote a path for embedding in a suggested command.
pub fn quote(path: &Path) -> String {
    #[cfg(windows)]
    {
        return quote_windows(path);
    }
    #[cfg(not(windows))]
    {
        return quote_unix(path);
    }
}

/// Whether the quoted form pastes back to the same path. Only UTF-8 names
/// are pastable; anything else renders escaped (see [`quote`]).
pub fn is_pastable(path: &Path) -> bool {
    path.to_str().is_some()
}

/// Note appended to a suggestion when one of its paths cannot be pasted.
/// Empty when everything pastes, so call sites append unconditionally.
pub fn unpastable_note(paths: &[&Path]) -> &'static str {
    if paths.iter().any(|path| !is_pastable(path)) {
        " (names with non-UTF-8 bytes cannot be pasted; retype them)"
    } else {
        ""
    }
}

#[cfg(not(windows))]
fn quote_unix(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // A leading dash parses as flags however it is quoted; `./` names the
    // same relative file and parses as a positional. Absolute paths never
    // start with a dash.
    let prefixed: Vec<u8> = if bytes.first() == Some(&b'-') {
        [b'.', b'/']
            .into_iter()
            .chain(bytes.iter().copied())
            .collect()
    } else {
        bytes.to_vec()
    };
    match std::str::from_utf8(&prefixed) {
        Ok(text) if needs_no_quotes(text) => text.to_string(),
        Ok(text) => quote_str(text),
        Err(_) => escape_bytes(&prefixed),
    }
}

/// Bytes safe to leave bare in POSIX shells (and fish/zsh in their
/// default modes): no expansions, no metacharacters, no history recall.
fn needs_no_quotes(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| {
            matches!(
                byte,
                b'a'..=b'z'
                    | b'A'..=b'Z'
                    | b'0'..=b'9'
                    | b'_'
                    | b'@'
                    | b'%'
                    | b'+'
                    | b'='
                    | b':'
                    | b','
                    | b'.'
                    | b'/'
                    | b'-'
            )
        })
}

/// Single-quote with the standard `'\''` escape for embedded quotes.
fn quote_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for part in text.split('\'') {
        // `split` yields empty edge parts; joining with the escape
        // closes, escapes, and reopens: 'foo'\''bar'.
        if out.len() > 1 {
            out.push_str("'\\''");
        }
        out.push_str(part);
    }
    out.push('\'');
    out
}

/// Non-UTF-8 bytes render as `\xNN` inside quotes: visibly escaped, and
/// visibly not the original name (see [`is_pastable`]).
fn escape_bytes(bytes: &[u8]) -> String {
    let mut out = String::from("'");
    for byte in bytes {
        if *byte < 0x80 {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("\\x{byte:02X}"));
        }
    }
    out.push('\'');
    out
}

#[cfg(windows)]
fn quote_windows(path: &Path) -> String {
    let text = path.to_string_lossy();
    let prefixed = if text.starts_with('-') {
        std::borrow::Cow::Owned(format!("./{text}"))
    } else {
        std::borrow::Cow::Borrowed(text.as_ref())
    };
    if needs_no_quotes(&prefixed) {
        prefixed.into_owned()
    } else {
        format!("\"{}\"", prefixed.replace('"', "\\\""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_stays_bare() {
        for clean in [
            "photos",
            "photos.tar.zst",
            "a/b/c",
            "./photos",
            "file-name_01.txt",
            "a=b,c:d@e+f%g",
        ] {
            assert_eq!(quote(Path::new(clean)), clean, "{clean}");
        }
    }

    #[test]
    fn hostile_names_quote() {
        assert_eq!(quote(Path::new("my photos")), "'my photos'");
        assert_eq!(
            quote(Path::new("my photos/x.tar.zst")),
            "'my photos/x.tar.zst'"
        );
        assert_eq!(quote(Path::new("o'clock")), "'o'\\''clock'");
        assert_eq!(quote(Path::new("it's x.tar.zst")), "'it'\\''s x.tar.zst'");
        assert_eq!(quote(Path::new("")), "''");
        assert_eq!(quote(Path::new("~root")), "'~root'");
        assert_eq!(quote(Path::new("a;b")), "'a;b'");
        assert_eq!(quote(Path::new("$x")), "'$x'");
    }

    #[test]
    fn leading_dash_names_the_same_file() {
        // Quoting cannot save a leading dash — the shell strips quotes
        // before flag parsing — so the suggestion spells `./-x`.
        assert_eq!(quote(Path::new("-x")), "./-x");
        assert_eq!(quote(Path::new("-my dir")), "'./-my dir'");
        // Absolute paths never start with a dash.
        assert_eq!(quote(Path::new("/-x")), "/-x");
    }

    #[test]
    #[cfg(unix)]
    fn quoted_forms_parse_back() {
        // The contract, executed: every quoted form re-parses to itself.
        for original in [
            "photos",
            "my photos",
            "o'clock",
            "it's x.tar.zst",
            "",
            "~root",
            "a;b",
            "$x",
            "a\nb",
        ] {
            let quoted = quote(Path::new(original));
            let out = std::process::Command::new("sh")
                .args(["-c", &format!("printf %s {quoted}")])
                .output()
                .expect("sh");
            assert!(out.status.success(), "{original:?} -> {quoted:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), original, "{quoted:?}");
        }
        // ... and the dash-prefixed form names the same file.
        let out = std::process::Command::new("sh")
            .args(["-c", "printf %s ./-x"])
            .output()
            .expect("sh");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "./-x");
    }

    #[test]
    #[cfg(unix)]
    fn non_utf8_escapes_and_says_so() {
        use std::os::unix::ffi::OsStringExt;
        let raw = std::ffi::OsString::from_vec(b"bad\xffname".to_vec());
        let path = Path::new(&raw);
        assert!(!is_pastable(path));
        assert_eq!(quote(path), "'bad\\xFFname'");
        assert!(unpastable_note(&[Path::new("fine"), path]).contains("cannot be pasted"));
        assert_eq!(unpastable_note(&[Path::new("fine")]), "");
        // No raw non-UTF-8 byte reaches the terminal.
        assert!(quote(path).is_ascii());
    }
}
