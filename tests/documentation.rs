use assert_cmd::Command;
// Used only by the shell-pipeline interop case, which is unix-only.
#[cfg(unix)]
use std::process::Command as StdCommand;

/// `docs/examples.sh` is a POSIX shell script, so this runs on unix only.
/// What it guards -- that the documented commands still work -- is covered on
/// every platform by the rest of the suite exercising the same commands.
#[cfg(unix)]
#[test]
fn documented_smoke_examples_run_against_current_binary() {
    let binary = env!("CARGO_BIN_EXE_xc");
    let status = StdCommand::new("sh")
        .arg("docs/examples.sh")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("XC_BIN", binary)
        .status()
        .expect("run documentation smoke examples");
    assert!(
        status.success(),
        "documentation smoke examples failed: {status}"
    );
}

#[test]
fn docs_name_only_commands_that_exist_today() {
    // U17: the top-level page is the five-job page; the full flag page lives
    // at `help --all`.
    let help = Command::cargo_bin("xc")
        .unwrap()
        .args(["help", "--all"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("info"));
    assert!(text.contains("list"));
    assert!(text.contains("backup"));
    assert!(text.contains("restore"));

    let examples = std::fs::read_to_string("docs/examples.md").unwrap();
    assert!(examples.contains("xc list"));
    assert!(examples.contains("xc info"));
    assert!(examples.contains("xc check"));
    assert!(examples.contains("xc -x"));
    assert!(examples.contains("--member"));
    assert!(examples.contains("--profile portable"));
}

/// The README is the reference: someone who reads only it should come away
/// knowing what `xc` does, how to invoke it, what it guarantees, and where the
/// rest lives.
///
/// This used to assert a nested "E0 shorthand reference" block with `####`
/// subsections. The README has since been restructured as a man page, with
/// those as top-level sections — a better shape serving the same purpose — and
/// the test kept failing on the old headings while 32 of its 37 exact-prose
/// needles no longer matched anything. Rewritten to pin the *obligations*:
/// which sections must exist, which documents must be reachable, and which
/// commitments must be stated. Wording is free to change; coverage is not.
#[test]
fn readme_is_a_complete_reference() {
    let raw = std::fs::read_to_string("README.md").unwrap();
    // Match against whitespace-collapsed prose. The README is hard-wrapped, so
    // a phrase like "fails closed" is routinely split across two lines and a
    // naive `contains` would report it missing when it is right there. Headings
    // and paths survive collapsing unchanged.
    let readme = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let require = |needle: &str, why: &str| {
        assert!(
            readme.contains(needle),
            "README.md is missing {why}: {needle}"
        );
    };

    // Man-page skeleton. A reader should be able to find each of these.
    for section in [
        "## NAME",
        "## SYNOPSIS",
        "## DESCRIPTION",
        "## INSTALL",
        "## COMMANDS",
        "## OPTIONS",
        "## PROFILES",
        "## ARCHIVE FORMATS",
        "## EXIT STATUS",
        "## ENVIRONMENT",
        "## EXAMPLES",
        "## COMPATIBILITY AND RELEASE STATUS",
        "## FILES",
        "## SEE ALSO",
    ] {
        require(section, "a reference section");
    }

    // Every job command is named.
    for command in ["xc pack", "xc unpack", "xc list", "xc check", "xc info"] {
        require(command, "a job command");
    }

    // The defaults that decide whether a first use is safe.
    for claim in [
        "isolated",     // unpack does not write into the current directory
        "transaction",  // extraction stages and commits
        "fails closed", // create refuses rather than producing a partial archive
        "--explain",    // the resolved plan is inspectable
    ] {
        require(claim, "a safety or inspectability guarantee");
    }

    // Output contracts, which callers pipe against.
    require("stdout/stderr contracts", "the stream contract");
    require("never echoed", "the password-handling commitment");

    // Generated artifacts, so a packager knows what to install and where it
    // comes from. Filenames rather than full paths: the README lists them in a
    // table under a single `docs/generated/` heading rather than repeating the
    // directory on every row, which is the more readable form.
    require(
        "docs/help-source.toml",
        "the source the artifacts are built from",
    );
    require("docs/generated/", "the generated artifact directory");
    for artifact in ["xc.1", "xc.bash", "xc.fish", "_xc"] {
        require(artifact, "a generated artifact");
    }

    // The prose docs must be reachable from the README, not just present on
    // disk — `tar_migration_has_at_least_fifteen_recipes...` checks contents.
    require("(docs/tar-migration.md)", "a link to the tar migration map");
    require("(docs/usability-study.md)", "a link to the usability study");

    // The release gate this project committed to.
    require("no telemetry", "the telemetry commitment");
    require("collects no usage data", "the telemetry commitment");
}

#[test]
fn tar_migration_has_at_least_fifteen_recipes_and_calls_out_differences() {
    let docs = std::fs::read_to_string("docs/tar-migration.md").unwrap();
    let recipe_rows = docs
        .lines()
        .filter(|line| line.starts_with("| `tar "))
        .count();
    assert!(
        recipe_rows >= 15,
        "only {recipe_rows} tar recipes documented"
    );
    assert!(docs.contains("Intentional difference"));
    assert!(docs.contains("not implemented"));

    let study = std::fs::read_to_string("docs/usability-study.md").unwrap();
    assert!(study.contains("80% first-attempt success"));
    assert!(study.contains("xc collects no usage"));
    assert!(study.contains("telemetry"));
}
