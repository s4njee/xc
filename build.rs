use std::process::Command;

#[path = "scripts/xc_docs.rs"]
mod xc_docs;

const HELP_SOURCE: &str = include_str!("docs/help-source.toml");

fn main() {
    println!("cargo:rerun-if-changed=docs/help-source.toml");
    println!("cargo:rerun-if-changed=scripts/xc_docs.rs");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/index");

    let generated_dir = std::env::var_os("OUT_DIR")
        .map(std::path::PathBuf::from)
        .expect("Cargo always provides OUT_DIR")
        .join("xc-docs");
    xc_docs::write_to(&generated_dir, HELP_SOURCE)
        .unwrap_or_else(|error| panic!("generate job-oriented documentation: {error}"));

    let git_sha = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=XC_GIT_SHA={git_sha}");

    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=XC_BUILD_PROFILE={profile}");
}
