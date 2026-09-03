//! Asking before using a free name (U10).
//!
//! Derived destinations may be clever; a path the user typed is literal.
//! When xc's own choice is taken, the safe default is one keypress, not a
//! retyped command — but only interactively. Scripts, pipes, `-q`, and
//! dry runs keep the existing collision error, which is why asking is
//! gated before anything is printed.
//!
//! The answer is read from the terminal (`/dev/tty`), never stdin, so
//! piped input cannot confirm anything and `xc unpack a.tar.zst < list`
//! behaves exactly like any other non-terminal stdin.

use std::io::{BufRead, IsTerminal, Write};

/// Parse one reply line. Empty (just Enter) accepts — `[Y/n]`.
/// `None` means unrecognized; the caller re-asks, bounded.
pub fn parse_answer(line: &str) -> Option<bool> {
    match line.trim().to_lowercase().as_str() {
        "" | "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

/// Whether asking is allowed at all: a terminal on stderr that the user
/// did not silence, and a run that will actually write (a dry run is
/// inspection and must not block on input).
pub fn can_prompt(quiet: bool, dry_run: bool) -> bool {
    !quiet && !dry_run && std::io::stderr().is_terminal()
}

/// Print `prompt` on stderr and read one reply from the terminal.
/// Anything but yes is safe: decline, EOF, an unreadable terminal, or
/// three unrecognized replies all answer no, and the caller keeps the
/// existing collision error.
pub fn confirm(prompt: &str) -> bool {
    if writeln!(std::io::stderr(), "{prompt}").is_err() {
        return false;
    }
    let _ = std::io::stderr().flush();
    let tty = match std::fs::File::open("/dev/tty") {
        Ok(tty) => tty,
        Err(_) => return false,
    };
    let mut reader = std::io::BufReader::new(tty);
    for _ in 0..3 {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return false,
            Ok(_) => match parse_answer(&line) {
                Some(yes) => return yes,
                None => {
                    let _ = writeln!(std::io::stderr(), "please answer y or n: {prompt}");
                    let _ = std::io::stderr().flush();
                }
            },
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_means_yes() {
        assert_eq!(parse_answer(""), Some(true));
        assert_eq!(parse_answer("\n"), Some(true));
        assert_eq!(parse_answer("y"), Some(true));
        assert_eq!(parse_answer("Y"), Some(true));
        assert_eq!(parse_answer("yes"), Some(true));
        assert_eq!(parse_answer("YES"), Some(true));
        assert_eq!(parse_answer("n"), Some(false));
        assert_eq!(parse_answer("no"), Some(false));
        assert_eq!(parse_answer("N"), Some(false));
        assert_eq!(parse_answer("maybe"), None);
        assert_eq!(parse_answer("yep"), None);
    }
}
