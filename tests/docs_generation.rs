use std::process::Command;

#[test]
fn checked_in_help_artifacts_match_the_single_source() {
    let status = Command::new(env!("CARGO_BIN_EXE_xc-docs"))
        .args(["--check"])
        .status()
        .expect("run xc-docs drift check");
    assert!(status.success(), "generated help artifacts are out of date");
}

#[test]
fn generated_help_covers_the_five_jobs_and_safe_defaults() {
    let text = std::fs::read_to_string("docs/generated/xc-help.txt")
        .expect("generated text help should be checked in");
    for command in [
        "xc pack project/",
        "xc list project.tar.zst",
        "xc check project.tar.zst",
        "xc unpack project.tar.zst",
        "xc -x --member project/config.yml",
    ] {
        assert!(
            text.contains(command),
            "missing core job command: {command}"
        );
    }
    for phrase in [
        "isolated directory",
        "existing paths are kept",
        "transactionally",
        "fails closed",
    ] {
        assert!(
            text.contains(phrase),
            "missing safe-default phrase: {phrase}"
        );
    }
}
