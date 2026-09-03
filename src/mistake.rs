//! U16: a typo is a typo, not a pack.
//!
//! Any first positional that is not a known subcommand today falls into the
//! classic surface as a source path, so `xc unpakc photos.tar.zst` becomes a
//! pack of a nonexistent file. Likewise a pasted tar cluster (`-czf`, …)
//! reaches clap, which reports an `unexpected argument` that explains nothing,
//! and tar-only long options (`--same-owner`, `-O`, `--listed-incremental`)
//! get the same stock error instead of a pointer at the migration table.
//!
//! All three checks run before clap ever sees the argv: the cluster and typo
//! checks need the first positional, and the long-option check needs the raw
//! tokens (clap's error does not carry which flag failed). Nothing here
//! touches the filesystem except the typo check's existence probe, which is
//! what keeps a real file named `unpakc` packable.

use crate::error::Error;
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// The job names a typo is measured against, in the order ties resolve.
pub const JOBS: &[&str] = &[
    "pack", "unpack", "check", "list", "info", "cat", "backup", "restore", "bench", "help",
];

/// Maximum edit distance that still reads as a typo rather than a path.
const MAX_TYPO_DISTANCE: usize = 2;

/// Levenshtein distance over chars, so non-ASCII words cost whole characters.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            curr[j + 1] = (prev[j] + usize::from(ca != cb))
                .min(prev[j + 1] + 1)
                .min(curr[j] + 1);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// The closest job name within [`MAX_TYPO_DISTANCE`], or `None`. Ties resolve
/// to the earliest name in [`JOBS`]. An exact job name is not a typo — clap
/// owns it. Matching is ASCII case-insensitive, so `PACK` still reads as a
/// typo rather than a missing file.
pub fn nearest_job(word: &str) -> Option<&'static str> {
    let lowered = word.to_ascii_lowercase();
    let mut best: Option<(&'static str, usize)> = None;
    for &job in JOBS {
        if word == job {
            return None;
        }
        let dist = edit_distance(&lowered, job);
        if dist <= MAX_TYPO_DISTANCE && best.is_none_or(|(_, d)| dist < d) {
            best = Some((job, dist));
        }
    }
    best.map(|(job, _)| job)
}

/// Check `argv[1]` before clap sees it: a tar cluster translates, a near-miss
/// of a job name becomes a typo error, and anything else (options, real
/// paths, exact jobs) passes through untouched.
pub fn check_first_arg(argv: &[OsString]) -> Option<Error> {
    let first = argv.get(1)?;
    let text = first.to_str()?;
    if let Some(cluster) = parse_cluster(text) {
        return Some(cluster_error(&cluster, &argv[2..]));
    }
    if text.starts_with('-') || text.is_empty() {
        return None;
    }
    // A file really named `unpakc` is still packable: the classic reading
    // wins whenever the name exists on disk.
    if Path::new(first).exists() {
        return None;
    }
    let job = nearest_job(text)?;
    let mut words = vec![OsString::from(job)];
    words.extend(argv[2..].iter().cloned());
    let rendered = render_suggestion(&words);
    Some(Error::usage(format!(
        "unknown command '{}' — did you mean '{job}'?\n  try: `{rendered}`",
        crate::error::safe_message(text),
    )))
}

/// A pasted tar short-option cluster: exactly one operation letter (`c`, `x`,
/// `t`), a required `f` (the archive operand follows the cluster), and only
/// otherwise-known tar letters. Anything else — including xc's own single
/// shorts like `-x` — is not a cluster and falls through to clap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cluster {
    op: Op,
    /// `-v` on a listing, which is `list --format long` rather than `list`.
    verbose: bool,
    /// `-O` streams a member to stdout: only `x ... -O archive member`
    /// translates (to `xc cat`); any other `-O` shape is untranslatable.
    stdout: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Create,
    Extract,
    List,
}

pub fn parse_cluster(arg: &str) -> Option<Cluster> {
    let letters = arg.strip_prefix('-')?;
    if letters.starts_with('-') || letters.len() < 2 || !letters.is_ascii() {
        return None;
    }
    if !letters.bytes().all(|b| {
        matches!(
            b,
            b'c' | b'x' | b't' | b'f' | b'v' | b'z' | b'j' | b'J' | b'p' | b'O' | b'k'
        )
    }) {
        return None;
    }
    let ops = letters
        .bytes()
        .filter(|b| matches!(b, b'c' | b'x' | b't'))
        .count();
    if ops != 1 || !letters.contains('f') {
        return None;
    }
    let op = if letters.contains('c') {
        Op::Create
    } else if letters.contains('x') {
        Op::Extract
    } else {
        Op::List
    };
    let stdout = letters.contains('O');
    if stdout && op != Op::Extract {
        return None;
    }
    Some(Cluster {
        op,
        verbose: letters.contains('v'),
        stdout,
    })
}

/// Translate a cluster plus its operands into job-surface argv (without the
/// leading `xc`), or `None` when the shape has no single xc spelling. Request
/// paths ride through as they were typed; quoting happens at render time.
pub fn translate(cluster: &Cluster, rest: &[OsString]) -> Option<Vec<OsString>> {
    if cluster.stdout {
        // `tar -xOf archive member` is the one stdout shape with an xc
        // spelling: exactly one member, which is what `xc cat` reads.
        if rest.len() == 2 && !is_flag(&rest[0]) && !is_flag(&rest[1]) {
            return Some(vec![
                OsString::from("cat"),
                rest[0].clone(),
                rest[1].clone(),
            ]);
        }
        return None;
    }
    match cluster.op {
        Op::Create => {
            // `tar -czf archive source...`: the archive follows `-f`, then
            // the sources. A `-C` anywhere means the operand layout is one
            // the job surface cannot spell (U18 owns `-C` on `pack`).
            if rest.len() >= 2 && !rest.iter().any(|arg| is_flag(arg.as_os_str())) {
                let mut argv = vec![OsString::from("pack")];
                argv.extend(rest[1..].iter().cloned());
                argv.push(OsString::from("--output"));
                argv.push(rest[0].clone());
                Some(argv)
            } else {
                None
            }
        }
        Op::Extract => {
            // `tar -xzf archive [-C dir]`: `-C` is the one flag the job
            // surface already spells (`--output`); anything else beside the
            // archive (members, extra flags) has no single spelling.
            let mut positional: Vec<&OsString> = Vec::new();
            let mut dir: Option<&OsString> = None;
            let mut iter = rest.iter().peekable();
            while let Some(arg) = iter.next() {
                if is_dash_c(arg) {
                    let value = iter.next()?;
                    if dir.is_some() || is_flag(value) {
                        return None;
                    }
                    dir = Some(value);
                } else if is_flag(arg) {
                    return None;
                } else {
                    positional.push(arg);
                }
            }
            if positional.len() != 1 {
                return None;
            }
            let mut argv = vec![OsString::from("unpack"), positional[0].clone()];
            if let Some(dir) = dir {
                argv.push(OsString::from("--output"));
                argv.push(dir.clone());
            }
            Some(argv)
        }
        Op::List => {
            if rest.len() == 1 && !is_flag(&rest[0]) {
                let mut argv = vec![OsString::from("list")];
                if cluster.verbose {
                    argv.push(OsString::from("--format"));
                    argv.push(OsString::from("long"));
                }
                argv.push(rest[0].clone());
                Some(argv)
            } else {
                None
            }
        }
    }
}

/// An operand that reads as a flag rather than a path. Anything starting
/// with `-` counts: a path so named would need `./` or `--` in the pasted
/// tar command, and guessing it is a path would mistranslate real flags.
fn is_flag(arg: &OsStr) -> bool {
    arg.as_encoded_bytes().len() > 1 && arg.as_encoded_bytes()[0] == b'-'
}

/// The `-C DIR` pair, in either spelling clap would accept bare.
fn is_dash_c(arg: &OsStr) -> bool {
    arg == OsStr::new("-C") || arg == OsStr::new("--directory")
}

fn render_suggestion(argv: &[OsString]) -> String {
    let mut named: Vec<&Path> = Vec::new();
    let words = argv
        .iter()
        .map(|word| {
            // Flags and job names render bare: `shell::quote` would read a
            // leading dash as a path needing `./`, which corrupts a flag
            // (`--output` is not `./--output`). Only real operands quote,
            // exactly when they need it (U15).
            if is_flag(word.as_os_str()) {
                return word.to_string_lossy().into_owned();
            }
            let path = Path::new(word);
            named.push(path);
            crate::shell::quote(path)
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("xc {words}{}", crate::shell::unpastable_note(&named))
}

fn cluster_error(cluster: &Cluster, rest: &[OsString]) -> Error {
    match translate(cluster, rest) {
        Some(argv) => Error::usage(format!(
            "that is a tar flag cluster; the xc command is: {}",
            render_suggestion(&argv),
        )),
        None => Error::usage(
            "that is a tar flag cluster, but xc cannot translate that shape; see docs/tar-migration.md for the xc command",
        ),
    }
}

/// Tar-only long options (and `-O`) that clap reports as `unexpected
/// argument`. Scans the raw argv up to `--`, so a file really named `-O`
/// stays reachable after `--`. Returns the message to print *instead of*
/// clap's error.
pub fn unimplemented_tar_option(argv: &[OsString]) -> Option<&'static str> {
    for arg in argv.iter().skip(1) {
        if arg == "--" {
            break;
        }
        let Some(text) = arg.to_str() else { continue };
        match text {
            "--same-owner" => {
                return Some(
                    "'--same-owner' is a tar option xc does not implement; restore ownership explicitly with --preserve ownership when extracting — see docs/tar-migration.md",
                );
            }
            "-O" => {
                return Some(
                    "'-O' is a tar option xc does not implement; xc cat reads one archive member to stdout — see docs/tar-migration.md",
                );
            }
            "--listed-incremental" => {
                return Some(
                    "'--listed-incremental' is a tar option xc does not implement; xc has no incremental snapshots — see docs/tar-migration.md",
                );
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn translated(cluster: &str, rest: &[&str]) -> Option<String> {
        let parsed = parse_cluster(cluster)?;
        let rest: Vec<OsString> = rest.iter().map(OsString::from).collect();
        translate(&parsed, &rest).map(|argv| render_suggestion(&argv))
    }

    /// The suggested argv really parses on the surface it suggests.
    fn parses(words: &[&str]) {
        let argv: Vec<OsString> = std::iter::once(OsString::from("xc"))
            .chain(words.iter().map(OsString::from))
            .collect();
        crate::cli::Cli::try_parse_from(&argv)
            .unwrap_or_else(|error| panic!("should parse {words:?}: {error}"));
    }

    #[test]
    fn distances_read_as_typos() {
        assert_eq!(edit_distance("unpakc", "unpack"), 2);
        assert_eq!(edit_distance("pack", "pack"), 0);
        assert_eq!(edit_distance("", "pack"), 4);
        assert_eq!(edit_distance("chek", "check"), 1);
        assert_eq!(edit_distance("lst", "list"), 1);
    }

    #[test]
    fn nearest_job_picks_and_thresholds() {
        assert_eq!(nearest_job("unpakc"), Some("unpack"));
        assert_eq!(nearest_job("chek"), Some("check"));
        assert_eq!(nearest_job("lst"), Some("list"));
        assert_eq!(nearest_job("PACK"), Some("pack"));
        // Exact jobs are not typos — clap owns them.
        assert_eq!(nearest_job("pack"), None);
        assert_eq!(nearest_job("help"), None);
        // Far from every job: a path, not a typo.
        assert_eq!(nearest_job("photos.tar.zst"), None);
        assert_eq!(nearest_job("xyz"), None);
    }

    #[test]
    fn xc_singles_are_not_clusters() {
        for single in ["-x", "-c", "-t", "-l", "-v", "-O", "-f", "-e", "-q"] {
            assert_eq!(parse_cluster(single), None, "{single}");
        }
        assert_eq!(parse_cluster("--zstd"), None);
        assert_eq!(parse_cluster("-"), None);
    }

    #[test]
    fn required_clusters_translate() {
        assert_eq!(
            translated("-czf", &["x.tgz", "photos"]),
            Some("xc pack photos --output x.tgz".to_string())
        );
        assert_eq!(
            translated("-xzf", &["x.tgz"]),
            Some("xc unpack x.tgz".to_string())
        );
        assert_eq!(
            translated("-xvf", &["x.tgz"]),
            Some("xc unpack x.tgz".to_string())
        );
        assert_eq!(
            translated("-cvzf", &["x.tgz", "photos"]),
            Some("xc pack photos --output x.tgz".to_string())
        );
        assert_eq!(
            translated("-tf", &["x.tgz"]),
            Some("xc list x.tgz".to_string())
        );
        assert_eq!(
            translated("-xJf", &["x.tgz"]),
            Some("xc unpack x.tgz".to_string())
        );
        assert_eq!(
            translated("-cjf", &["x.tgz", "photos"]),
            Some("xc pack photos --output x.tgz".to_string())
        );
    }

    #[test]
    fn every_required_translation_parses() {
        parses(&["pack", "photos", "--output", "x.tgz"]);
        parses(&["unpack", "x.tgz"]);
        parses(&["list", "x.tgz"]);
        parses(&["unpack", "x.tgz", "--output", "restore"]);
        parses(&["list", "--format", "long", "x.tgz"]);
        parses(&["cat", "x.tgz", "photos/a.txt"]);
    }

    #[test]
    fn table_shapes_translate() {
        // -C on extract is `--output` (migration rows 9–10).
        assert_eq!(
            translated("-xzf", &["x.tgz", "-C", "restore"]),
            Some("xc unpack x.tgz --output restore".to_string())
        );
        // -v on list is the long format (migration row 7).
        assert_eq!(
            translated("-tvf", &["x.tgz"]),
            Some("xc list --format long x.tgz".to_string())
        );
        // -O with exactly one member is `cat` (the -xOf row).
        assert_eq!(
            translated("-xOf", &["x.tgz", "photos/a.txt"]),
            Some("xc cat x.tgz photos/a.txt".to_string())
        );
        // Spaced paths quote (U15); the suggestion still names one archive.
        assert_eq!(
            translated("-czf", &["my arch.tgz", "my photos"]),
            Some("xc pack 'my photos' --output 'my arch.tgz'".to_string())
        );
    }

    #[test]
    fn untranslatable_shapes_are_none() {
        let none = |cluster: &str, rest: &[&str]| {
            assert_eq!(translated(cluster, rest), None, "{cluster} {rest:?}");
        };
        // No operands at all.
        none("-czf", &[]);
        none("-xzf", &[]);
        none("-tf", &[]);
        // Create without a source, or with a -C the job surface lacks.
        none("-czf", &["x.tgz"]);
        none("-czf", &["x.tgz", "-C", "src", "photos"]);
        // Extract with members is selective restore, not one command.
        none("-xf", &["x.tgz", "member"]);
        none("-xf", &["x.tgz", "-C"]);
        // List takes exactly one archive.
        none("-tf", &["a.tgz", "b.tgz"]);
        // -O with anything but exactly [archive, member].
        none("-xOf", &["x.tgz"]);
        none("-xOf", &["x.tgz", "a", "b"]);
        // Unknown letters and multi-op clusters are not clusters at all.
        assert_eq!(parse_cluster("-czq"), None);
        assert_eq!(parse_cluster("-cxf"), None);
        assert_eq!(parse_cluster("-cf9"), None);
    }
}
