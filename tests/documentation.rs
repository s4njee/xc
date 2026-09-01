use assert_cmd::Command;
use std::process::Command as StdCommand;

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
    let help = Command::cargo_bin("xc")
        .unwrap()
        .arg("--help")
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

#[test]
fn readme_documents_e0_shorthand_reference() {
    let readme = std::fs::read_to_string("README.md").unwrap();
    let require = |needle: &str| {
        assert!(
            readme.contains(needle),
            "README.md is missing E0 shorthand documentation: {needle}"
        );
    };

    require("### E0 shorthand reference");
    require("#### NAME");
    require("#### SYNOPSIS");
    require("#### COMMANDS");
    require("xc pack SOURCE... [ARCHIVE]");
    require("xc list ARCHIVE");
    require("xc check ARCHIVE");
    require("xc unpack ARCHIVE [--output DIR | --here]");

    require("`pack SOURCE... [ARCHIVE]`");
    require("recognized archive suffix");
    require("vacation-photos.tar.zst");
    require("isolated sibling directory");

    require("#### OPTIONS");
    require("zstd level **11**");
    require("xc pack photos/ --explain --dry-run");
    require("resolved format, level, threads, metadata policy");

    require("#### OUTPUT, SAFETY, AND DIAGNOSTICS");
    require("stages before commit");
    require("keeps existing");
    require("creation fails closed");
    require("`--quiet`");
    require("stdout/stderr contracts");
    require("password inputs are never echoed");

    require("Missing sources, likely reversed restores");
    require("xc pack SOURCE");
    require("xc unpack ARCHIVE");
    require("Suggestions never invent an overwrite");

    require("#### HELP AND FILES");
    require("docs/help-source.toml");
    require("docs/generated/xc.1");
    require("docs/generated/xc.bash");
    require("docs/generated/_xc");
    require("docs/generated/xc.fish");

    require("#### COMPATIBILITY AND RELEASE STATUS");
    require("[tar migration map](docs/tar-migration.md)");
    require("(docs/usability-study.md)");
    require("no-telemetry release gate");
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
