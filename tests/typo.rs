//! U16: a typo is a typo, not a pack; a pasted tar cluster translates.
//!
//! A first positional that is not a job, an option, or a path on disk gets a
//! `did you mean` with the full corrected command (exit 1). A real file of
//! that name keeps the classic reading. Tar clusters translate to the job
//! surface before clap sees them, and tar-only long options name the
//! migration page instead of `unexpected argument`.

use assert_cmd::Command;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn run(dir: &std::path::Path, args: &[&str]) -> (String, String, i32) {
    let output = xc().current_dir(dir).args(args).output().expect("run xc");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
fn typo_suggests_the_job_and_the_full_command() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), b"hi\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "a.txt", "--output", "photos.tar.zst"])
        .assert()
        .success();

    let (_, text, code) = run(dir.path(), &["unpakc", "photos.tar.zst"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("xc: unknown command 'unpakc' — did you mean 'unpack'?"),
        "exact typo line:\n{text}"
    );
    assert!(
        text.contains("try: `xc unpack photos.tar.zst`"),
        "the remaining arguments ride along, quoted:\n{text}"
    );
}

#[test]
fn typo_keeps_flags_and_quotes_paths_in_the_suggestion() {
    let dir = tempdir().unwrap();
    let (_, text, code) = run(dir.path(), &["chek", "my arch.tar.zst", "--json"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("try: `xc check 'my arch.tar.zst' --json`"),
        "flags stay bare, paths quote:\n{text}"
    );
}

#[test]
fn a_real_file_named_like_a_typo_keeps_the_classic_reading() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("unpakc"), b"data\n").unwrap();
    let (_, text, code) = run(dir.path(), &["unpakc", "out.tar.zst"]);
    assert_eq!(code, 0, "{text}");
    assert!(dir.path().join("out.tar.zst").exists(), "{text}");
}

#[test]
fn pasted_tar_clusters_translate() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("photos")).unwrap();
    fs::write(dir.path().join("photos/a.txt"), b"hi\n").unwrap();

    // Cluster, operands, and the exact translated command.
    let cases: &[(&[&str], &str)] = &[
        (
            &["-czf", "x.tgz", "photos"],
            "that is a tar flag cluster; the xc command is: xc pack photos --output x.tgz",
        ),
        (
            &["-cvzf", "x.tgz", "photos"],
            "that is a tar flag cluster; the xc command is: xc pack photos --output x.tgz",
        ),
        (
            &["-cjf", "x.tgz", "photos"],
            "that is a tar flag cluster; the xc command is: xc pack photos --output x.tgz",
        ),
        (
            &["-xzf", "x.tgz"],
            "that is a tar flag cluster; the xc command is: xc unpack x.tgz",
        ),
        (
            &["-xvf", "x.tgz"],
            "that is a tar flag cluster; the xc command is: xc unpack x.tgz",
        ),
        (
            &["-xJf", "x.tgz"],
            "that is a tar flag cluster; the xc command is: xc unpack x.tgz",
        ),
        (
            &["-tf", "x.tgz"],
            "that is a tar flag cluster; the xc command is: xc list x.tgz",
        ),
        (
            &["-xzf", "x.tgz", "-C", "restore"],
            "that is a tar flag cluster; the xc command is: xc unpack x.tgz --output restore",
        ),
        (
            &["-tvf", "x.tgz"],
            "that is a tar flag cluster; the xc command is: xc list --format long x.tgz",
        ),
    ];
    for (args, expected) in cases {
        let (_, text, code) = run(dir.path(), args);
        assert_eq!(code, 1, "{args:?}:\n{text}");
        assert!(
            text.contains(expected),
            "{args:?} should translate to {expected}:\n{text}"
        );
    }
}

#[test]
fn translated_commands_run() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("photos")).unwrap();
    fs::write(dir.path().join("photos/a.txt"), b"hi\n").unwrap();

    // The pack and unpack translations, executed as printed.
    let (_, text, code) = run(dir.path(), &["pack", "photos", "--output", "x.tar.gz"]);
    assert_eq!(code, 0, "{text}");
    let (out, text, code) = run(dir.path(), &["list", "x.tar.gz"]);
    assert_eq!(code, 0, "{text}");
    assert!(out.contains("photos/a.txt"), "{out}");
    let (_, text, code) = run(dir.path(), &["unpack", "x.tar.gz", "--output", "restore"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        fs::read(dir.path().join("restore/photos/a.txt")).unwrap(),
        b"hi\n"
    );
}

#[test]
fn tar_only_options_name_the_migration_page() {
    let dir = tempdir().unwrap();
    for token in ["--same-owner", "-O", "--listed-incremental"] {
        let (_, text, code) = run(dir.path(), &[token]);
        assert_eq!(code, 1, "{token}:\n{text}");
        assert!(
            text.contains("is a tar option xc does not implement")
                && text.contains("docs/tar-migration.md"),
            "{token} must name the migration page, not `unexpected argument`:\n{text}"
        );
        assert!(
            !text.contains("unexpected argument"),
            "{token} must replace the stock error, not repeat it:\n{text}"
        );
    }
}

#[test]
fn dash_dash_keeps_tar_spellings_as_paths() {
    let dir = tempdir().unwrap();
    // `--same-owner` after `--` is a positional, not an option: no hijack.
    let (_, text, code) = run(dir.path(), &["--", "--same-owner"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        !text.contains("tar-migration.md"),
        "a positional must not trigger the migration pointer:\n{text}"
    );
}
