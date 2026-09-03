use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn text_of(output: &std::process::Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// U17: bare `xc`, `xc help`, and `xc --help` print the job page — one line
/// per job, one example each, the safe-defaults sentence, and pointers at the
/// deeper help — and agree with `docs/generated/xc-help.txt`.
#[test]
fn the_job_page_is_the_first_page() {
    let checked_in =
        std::fs::read_to_string("docs/generated/xc-help.txt").expect("checked-in job page");
    for args in [vec![], vec!["help"], vec!["--help"], vec!["-h"]] {
        let output = if args.is_empty() {
            xc().output().unwrap()
        } else {
            xc().args(&args).output().unwrap()
        };
        assert!(output.status.success(), "{args:?}: {output:?}");
        let (stdout, stderr) = text_of(&output);
        assert!(stderr.is_empty(), "{args:?} wrote to stderr: {stderr}");
        assert_eq!(stdout, checked_in, "{args:?} disagrees with xc-help.txt");
    }
}

/// U17: the page fits in 24 lines — it is a glance, not a manual.
#[test]
fn the_job_page_fits_in_24_lines() {
    let output = xc().output().unwrap();
    let (stdout, _) = text_of(&output);
    let lines = stdout.lines().count();
    assert!(lines <= 24, "job page is {lines} lines");
}

/// U17: one example per core job, the safe-defaults sentence, and pointers at
/// `xc help --all` / `xc help <job>`.
#[test]
fn the_job_page_names_jobs_examples_and_deeper_help() {
    let output = xc().output().unwrap();
    let (stdout, _) = text_of(&output);
    for command in [
        "xc pack project/",
        "xc list project.tar.zst",
        "xc check project.tar.zst",
        "xc unpack project.tar.zst",
        "xc -x --member project/config.yml",
    ] {
        assert!(stdout.contains(command), "missing example: {command}");
    }
    for phrase in [
        "isolated directory",
        "existing paths are kept",
        "transactionally",
        "fails closed",
    ] {
        assert!(stdout.contains(phrase), "missing safe-default: {phrase}");
    }
    assert!(stdout.contains("xc help --all"), "no --all pointer");
    assert!(stdout.contains("xc help <job>"), "no <job> pointer");
}

/// U17: `xc help --all` prints today's full page, byte-identical to what
/// `xc --help` printed before this story.
#[test]
fn help_all_is_the_old_full_page() {
    let output = xc().args(["help", "--all"]).output().unwrap();
    assert!(output.status.success());
    let (stdout, stderr) = text_of(&output);
    assert!(stderr.is_empty(), "help --all wrote to stderr: {stderr}");
    assert!(stdout.contains("Usage: xc"), "not the full page:\n{stdout}");
    assert!(stdout.contains("--zstd"), "full page lost the codec flags");
    assert!(stdout.contains("Commands:"), "full page lost the job list");
    assert!(
        stdout.lines().count() > 100,
        "full page looks truncated:\n{stdout}"
    );
}

/// U17: `xc help <job>` is `xc <job> --help`, for every job.
#[test]
fn help_job_matches_job_help() {
    for job in [
        "pack", "unpack", "check", "cat", "bench", "info", "list", "backup", "restore",
    ] {
        let via_help = xc().args(["help", job]).output().unwrap();
        assert!(via_help.status.success(), "help {job}: {via_help:?}");
        let direct = xc().args([job, "--help"]).output().unwrap();
        assert!(direct.status.success(), "{job} --help: {direct:?}");
        let (help_out, help_err) = text_of(&via_help);
        let (direct_out, _) = text_of(&direct);
        assert!(help_err.is_empty(), "help {job} wrote to stderr");
        assert_eq!(
            help_out, direct_out,
            "xc help {job} differs from xc {job} --help"
        );
    }
}

/// U17: the no-subcommand usage error keeps its targeted message and does not
/// print either page.
#[test]
fn the_usage_error_is_not_either_page() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("src"), b"hi\n").unwrap();
    xc().current_dir(dir.path())
        .args(["src"])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("missing destination"))
        .stderr(contains("did you mean `xc pack src`?"))
        .stderr(contains("Usage: xc").not())
        .stderr(contains("Core jobs:").not());
}

/// U17: an unknown `help` topic keeps clap's error, not the job page.
#[test]
fn help_unknown_topic_is_still_an_error() {
    xc().args(["help", "frobnicate"])
        .assert()
        .failure()
        .stderr(contains("unrecognized subcommand"));
}
