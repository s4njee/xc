//! The engine must be embeddable: it never writes to the terminal, never
//! installs signal handlers and never ends the process. Those belong to the
//! `xc` and `xct` frontends. This test fails the build when the engine's
//! source reaches for any of them.
//!
//! Comments are ignored, and so is everything from a file's trailing
//! `#[cfg(test)] mod tests` block on, because unit tests may print.

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN: &[&str] = &[
    "eprintln!",
    "println!",
    "eprint!",
    "print!",
    "dbg!",
    "io::stdout()",
    "io::stderr()",
    "process::exit",
    "process::abort",
    "sigaction",
    "libc::signal",
];

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn engine_source_has_no_terminal_output_signals_or_exit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    files.sort();
    assert!(files.len() > 10, "found only {files:?} under {root:?}");

    let mut violations = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if *line == "#[cfg(test)]"
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.starts_with("mod tests"))
            {
                break;
            }
            let code = line.split("//").next().unwrap_or_default();
            for pattern in FORBIDDEN {
                // `print!` also matches inside `println!`, so list longer
                // patterns first and report each line once.
                if code.contains(pattern) {
                    violations.push(format!(
                        "{}:{}: `{pattern}`: {}",
                        file.strip_prefix(&root).unwrap().display(),
                        index + 1,
                        line.trim()
                    ));
                    break;
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "xc-core must report through progress observers, diagnostics and \
         errors instead of the terminal, and leave signals and exit to its \
         caller:\n{}",
        violations.join("\n")
    );
}
