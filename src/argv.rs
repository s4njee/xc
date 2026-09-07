//! Normalizing pre-pass over argv so clap never sees `-19` or `-T0`.
//!
//! Pure function, no I/O. See plan.md §3.

use std::ffi::{OsStr, OsString};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NormalizeError {
    #[error(
        "ambiguous short option cluster containing a digit: '{token}'\n  \
         xc does not guess at clustered flags with numbers; write them separately\n  \
         (e.g. -c -f --level 9) or pass a filename as ./{token} or after --"
    )]
    DigitCluster { token: String },
}

/// Rewrite zstd/xz-style short forms into clap-friendly long options.
///
/// - `-<digits>` → `--level <digits>`
/// - `-T<digits>` → `--threads <digits>`
/// - `-T` followed by a digit token → `--threads <token>`
/// - tokens after `--` are passed through
/// - any other short cluster that contains a digit is rejected
pub fn normalize(args: Vec<OsString>) -> Result<Vec<OsString>, NormalizeError> {
    let mut iter = args.into_iter();
    let mut out = Vec::new();
    if let Some(prog) = iter.next() {
        out.push(prog);
    }

    let mut passthrough = false;
    let mut iter = iter.peekable();
    while let Some(arg) = iter.next() {
        if passthrough {
            out.push(arg);
            continue;
        }
        if arg == "--" {
            passthrough = true;
            out.push(arg);
            continue;
        }
        match classify(&arg) {
            Class::Pass => out.push(arg),
            Class::Level => {
                // `classify` already verified the token is `-` + ASCII digits.
                let digits = arg
                    .to_str()
                    .expect("level token is utf-8")
                    .trim_start_matches('-');
                out.push(OsString::from("--level"));
                out.push(OsString::from(digits));
            }
            Class::ThreadsAttached => {
                // `-T<digits>`: drop the leading `-T`
                let digits = arg
                    .to_str()
                    .expect("threads token is utf-8")
                    .trim_start_matches("-T");
                out.push(OsString::from("--threads"));
                out.push(OsString::from(digits));
            }
            Class::ThreadsBare => {
                out.push(OsString::from("--threads"));
                if iter.peek().is_some_and(|next| is_digit_token(next)) {
                    out.push(iter.next().expect("peeked digit token"));
                }
            }
            Class::DigitCluster => {
                return Err(NormalizeError::DigitCluster {
                    token: arg.to_string_lossy().into_owned(),
                });
            }
        }
    }
    Ok(out)
}

enum Class {
    Pass,
    Level,
    ThreadsAttached,
    ThreadsBare,
    DigitCluster,
}

fn classify(arg: &OsStr) -> Class {
    let Some(s) = arg.to_str() else {
        return Class::Pass;
    };
    if !s.starts_with('-') || s.starts_with("--") || s == "-" {
        return Class::Pass;
    }
    let rest = &s[1..];
    if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
        return Class::Level;
    }
    if rest == "T" {
        return Class::ThreadsBare;
    }
    if let Some(digits) = rest.strip_prefix('T')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return Class::ThreadsAttached;
    }
    if rest.chars().any(|c| c.is_ascii_digit()) {
        return Class::DigitCluster;
    }
    Class::Pass
}

fn is_digit_token(s: &OsStr) -> bool {
    s.to_str()
        .is_some_and(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(args: &[&str]) -> Vec<String> {
        normalize(args.iter().map(OsString::from).collect())
            .unwrap()
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    fn err(args: &[&str]) -> NormalizeError {
        normalize(args.iter().map(OsString::from).collect()).unwrap_err()
    }

    #[test]
    fn level_short_form() {
        assert_eq!(
            n(&["xc", "--zstd", "-19", "a", "b"]),
            ["xc", "--zstd", "--level", "19", "a", "b"]
        );
        assert_eq!(n(&["xc", "-1"]), ["xc", "--level", "1"]);
        assert_eq!(n(&["xc", "-0"]), ["xc", "--level", "0"]);
        assert_eq!(n(&["xc", "-22"]), ["xc", "--level", "22"]);
    }

    #[test]
    fn threads_attached() {
        assert_eq!(n(&["xc", "-T0"]), ["xc", "--threads", "0"]);
        assert_eq!(n(&["xc", "-T16"]), ["xc", "--threads", "16"]);
    }

    #[test]
    fn threads_separate_digit_token() {
        assert_eq!(
            n(&["xc", "-T", "4", "src", "dst"]),
            ["xc", "--threads", "4", "src", "dst"]
        );
        assert_eq!(n(&["xc", "-T", "0"]), ["xc", "--threads", "0"]);
    }

    #[test]
    fn threads_bare_does_not_consume_non_digit() {
        assert_eq!(
            n(&["xc", "-T", "folder", "out.tar.zst"]),
            ["xc", "--threads", "folder", "out.tar.zst"]
        );
        assert_eq!(n(&["xc", "-T", "--", "4"]), ["xc", "--threads", "--", "4"]);
        assert_eq!(n(&["xc", "-T"]), ["xc", "--threads"]);
    }

    #[test]
    fn combined_level_and_threads() {
        assert_eq!(
            n(&["xc", "--zstd", "-T0", "-19", "folder", "file.tar.zst"]),
            [
                "xc",
                "--zstd",
                "--threads",
                "0",
                "--level",
                "19",
                "folder",
                "file.tar.zst"
            ]
        );
        assert_eq!(
            n(&["xc", "--zstd", "-19", "-T0", "folder", "file.tar.zst"]),
            [
                "xc",
                "--zstd",
                "--level",
                "19",
                "--threads",
                "0",
                "folder",
                "file.tar.zst"
            ]
        );
    }

    #[test]
    fn double_dash_passthrough() {
        assert_eq!(
            n(&["xc", "--zstd", "--", "-19", "out.zst"]),
            ["xc", "--zstd", "--", "-19", "out.zst"]
        );
        assert_eq!(n(&["xc", "--", "-T0", "-cf9"]), ["xc", "--", "-T0", "-cf9"]);
    }

    #[test]
    fn dotted_negative_filename_untouched() {
        assert_eq!(n(&["xc", "./-19", "out.zst"]), ["xc", "./-19", "out.zst"]);
    }

    #[test]
    fn long_forms_untouched() {
        assert_eq!(
            n(&["xc", "--level", "19", "--threads", "0"]),
            ["xc", "--level", "19", "--threads", "0"]
        );
    }

    #[test]
    fn short_clusters_without_digits_pass() {
        assert_eq!(
            n(&["xc", "-cf", "-v", "-vv", "-x"]),
            ["xc", "-cf", "-v", "-vv", "-x"]
        );
        // xc's own clusters: `-f` is `--force`, so these are xc spellings
        // and not tar pastes (see `mistake::owner`).
        assert_eq!(
            n(&["xc", "-tf", "-cvf", "-tvf"]),
            ["xc", "-tf", "-cvf", "-tvf"]
        );
    }

    #[test]
    fn digit_cluster_rejected() {
        match err(&["xc", "-cf9"]) {
            NormalizeError::DigitCluster { token } => assert_eq!(token, "-cf9"),
        }
        match err(&["xc", "-x1"]) {
            NormalizeError::DigitCluster { token } => assert_eq!(token, "-x1"),
        }
        match err(&["xc", "-19foo"]) {
            NormalizeError::DigitCluster { token } => assert_eq!(token, "-19foo"),
        }
        match err(&["xc", "-T0x"]) {
            NormalizeError::DigitCluster { token } => assert_eq!(token, "-T0x"),
        }
        match err(&["xc", "-t0"]) {
            NormalizeError::DigitCluster { token } => assert_eq!(token, "-t0"),
        }
    }

    #[test]
    fn empty_and_prog_only() {
        assert!(n(&[]).is_empty());
        assert_eq!(n(&["xc"]), ["xc"]);
    }

    #[test]
    fn hyphen_stdin_token_untouched() {
        assert_eq!(n(&["xc", "-"]), ["xc", "-"]);
    }

    #[test]
    fn idempotent_on_normalized_argv() {
        let once = n(&["xc", "--zstd", "-19", "-T0", "folder", "file.tar.zst"]);
        let twice = n(&once.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(once, twice);
    }
}
