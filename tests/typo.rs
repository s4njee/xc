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
    // The rule under test is *which* words get quoted -- the path does, the
    // flag does not. How a quote is spelled is `shell::quote`'s business and
    // differs by platform: POSIX shells take `'...'`, cmd and PowerShell take
    // `"..."`.
    let quoted = if cfg!(windows) {
        "try: `xc check \"my arch.tar.zst\" --json`"
    } else {
        "try: `xc check 'my arch.tar.zst' --json`"
    };
    assert!(
        text.contains(quoted),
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
            &["-xzf", "x.tgz", "-C", "restore"],
            "that is a tar flag cluster; the xc command is: xc unpack x.tgz --output restore",
        ),
        (
            &["-xpf", "x.tgz"],
            "that is a tar flag cluster; the xc command is: xc unpack x.tgz",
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

/// xc's classic `-f` is `--force`, so `-cf`, `-tf`, `-cvf` and `-tvf` are
/// xc's own spellings: the tar translator must not intercept them, and must
/// not intercept them *sometimes* depending on where they sit in the argv.
#[test]
fn xc_short_clusters_reach_clap_instead_of_translating() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("photos")).unwrap();
    fs::write(dir.path().join("photos/a.txt"), b"hi\n").unwrap();

    // `-cf` leading the argv is a create, exactly as it is after `--zstd`.
    let (_, text, code) = run(dir.path(), &["-cf", "--zstd", "photos", "z3.tar.zst", "-q"]);
    assert_eq!(
        code, 0,
        "-cf must not be refused as an untranslatable tar shape:\n{text}"
    );
    assert!(dir.path().join("z3.tar.zst").exists(), "{text}");
    let (_, text, code) = run(dir.path(), &["--zstd", "-cf", "photos", "z4.tar.zst", "-q"]);
    assert_eq!(code, 0, "{text}");
    assert!(dir.path().join("z4.tar.zst").exists(), "{text}");

    // The clustered `f` really is `--force`: the second create replaces an
    // archive that a bare `-c` refuses to touch.
    let (_, text, code) = run(dir.path(), &["-c", "--zstd", "photos", "z3.tar.zst", "-q"]);
    assert_ne!(code, 0, "a bare -c must not overwrite:\n{text}");
    let (_, text, code) = run(dir.path(), &["-cf", "--zstd", "photos", "z3.tar.zst", "-q"]);
    assert_eq!(code, 0, "-cf must overwrite:\n{text}");

    // `-tf ARCHIVE` is xc's test, not tar's list: the collision resolves in
    // xc's favor rather than silently running a different operation.
    for cluster in ["-tf", "-tvf"] {
        let (_, text, code) = run(dir.path(), &[cluster, "z3.tar.zst"]);
        assert_eq!(code, 0, "{cluster} must check the archive:\n{text}");
        assert!(
            !text.contains("tar flag cluster"),
            "{cluster} is an xc spelling, not a tar paste:\n{text}"
        );
        assert!(
            text.contains("checked z3.tar.zst"),
            "{cluster} must run xc's test, not suggest list:\n{text}"
        );
    }

    // `-cvf` likewise: create, verbose, force.
    let (_, text, code) = run(dir.path(), &["-cvf", "--zstd", "photos", "z5.tar.zst"]);
    assert_eq!(code, 0, "{text}");
    assert!(dir.path().join("z5.tar.zst").exists(), "{text}");
}

/// `-xf` is all-xc letters, but xc rejects `--force` for archive
/// extraction, so it translates when the operands name an xc command and
/// otherwise stays xc's — a raw-stream extraction is a real `-xf` command.
#[test]
fn extract_clusters_translate_only_when_there_is_an_xc_command() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("raw.txt"), b"hello raw\n").unwrap();
    let (_, text, code) = run(
        dir.path(),
        &["-c", "--zstd", "raw.txt", "raw.txt.zst", "-q"],
    );
    assert_eq!(code, 0, "{text}");
    fs::write(dir.path().join("out.bin"), b"old\n").unwrap();

    let (_, text, code) = run(
        dir.path(),
        &["-xf", "raw.txt.zst", "out.bin", "--raw-output-file"],
    );
    assert_eq!(code, 0, "a raw-stream -xf is xc's own command:\n{text}");
    assert_eq!(
        fs::read(dir.path().join("out.bin")).unwrap(),
        b"hello raw\n"
    );

    // With one archive operand there *is* an xc command to name.
    let (_, text, code) = run(dir.path(), &["-xf", "raw.txt.zst"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("the xc command is: xc unpack raw.txt.zst"),
        "{text}"
    );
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
