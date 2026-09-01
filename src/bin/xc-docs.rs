#[path = "../../scripts/xc_docs.rs"]
mod xc_docs;

use std::env;
use std::path::PathBuf;

const SOURCE: &str = include_str!("../../docs/help-source.toml");

fn main() {
    let mut check = false;
    let mut write = false;
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut args = env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--check" => check = true,
            "--write" => write = true,
            "--root" => {
                root = PathBuf::from(args.next().unwrap_or_else(|| usage("--root needs a path")));
            }
            "-h" | "--help" => {
                println!("xc-docs [--check | --write] [--root PATH]");
                return;
            }
            other => usage(&format!("unknown argument: {other}")),
        }
    }
    if check == write || (!check && !write) {
        usage("choose exactly one of --check or --write");
    }

    let generated = root.join("docs/generated");
    let result = if check {
        xc_docs::check_dir(&generated, SOURCE)
    } else {
        xc_docs::write_to(&generated, SOURCE).map(|paths| {
            for path in paths {
                println!("wrote {}", path.display());
            }
        })
    };
    if let Err(error) = result {
        eprintln!("xc-docs: {error}");
        std::process::exit(1);
    }
}

fn usage(message: &str) -> ! {
    eprintln!("xc-docs: {message}\nusage: xc-docs [--check | --write] [--root PATH]");
    std::process::exit(2);
}
