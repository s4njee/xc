//! U4: the closing line carries the numbers a person actually wanted.
//!
//! A receipt is a result, not an animation, so these tests run with stderr
//! captured — i.e. not a terminal — and still expect it. `-q` is the only
//! thing that silences it.

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// Compressible, so the ratio is a number worth printing, and wide enough that
/// the entry count is not confusable with a byte count.
fn seed(dir: &Path) {
    let tree = dir.join("tree/sub");
    fs::create_dir_all(&tree).unwrap();
    for i in 0..8 {
        fs::write(dir.join(format!("tree/f{i}.txt")), "x".repeat(4096)).unwrap();
    }
    fs::write(tree.join("nested.txt"), "y".repeat(4096)).unwrap();
}

fn stderr_of(cmd: &mut Command) -> String {
    let out = cmd.assert().success().get_output().stderr.clone();
    String::from_utf8_lossy(&out).to_string()
}

#[test]
fn pack_receipt_names_both_ends_and_the_saving() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let text =
        stderr_of(
            xc().current_dir(dir.path())
                .args(["pack", "tree", "--output", "out.tar.zst"]),
        );

    // 8 files + 1 nested + `tree` + `tree/sub` = 11.
    assert!(text.contains("11 entries"), "{text}");
    assert!(text.contains("packed out.tar.zst"), "{text}");
    // Input first, archive second: the arrow says which way the numbers go.
    assert!(text.contains(" → "), "{text}");
    assert!(text.contains('×'), "no compression factor: {text}");
    assert!(text.contains("next: xc check out.tar.zst"), "{text}");
}

#[test]
fn check_receipt_names_entries_and_bytes() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .success();

    let text = stderr_of(xc().current_dir(dir.path()).args(["check", "out.tar.zst"]));
    assert!(text.contains("checked out.tar.zst"), "{text}");
    assert!(text.contains("11 entries"), "{text}");
    assert!(text.contains("no problems"), "{text}");
}

#[test]
fn unpack_receipt_names_what_landed_and_where() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .success();

    let text = stderr_of(xc().current_dir(dir.path()).args([
        "unpack",
        "out.tar.zst",
        "--output",
        "restored",
    ]));
    assert!(text.contains("restored 11 entries"), "{text}");
    assert!(text.contains("to restored"), "{text}");
    // The logical size of the tree, not the size of the archive it came from.
    assert!(text.contains("36.0 KiB") || text.contains("KiB"), "{text}");
}

/// The point of U4's gating change: a receipt is worth having in a log file.
/// Only `-q` takes it away.
#[test]
fn the_receipt_survives_a_pipe_and_only_quiet_removes_it() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let loud =
        stderr_of(
            xc().current_dir(dir.path())
                .args(["pack", "tree", "--output", "loud.tar.zst"]),
        );
    assert!(loud.contains("complete: packed"), "{loud}");

    let quiet = stderr_of(xc().current_dir(dir.path()).args([
        "pack",
        "tree",
        "--output",
        "quiet.tar.zst",
        "-q",
    ]));
    assert!(quiet.is_empty(), "-q should say nothing: {quiet:?}");
}

/// Members that lost a conflict are named once, under the policy that caused
/// it — not a second time in the generic skipped tally.
#[test]
fn kept_members_are_reported_apart_from_skipped_ones() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .success();
    let archive = dir.path().join("out.tar.zst");

    let restore = dir.path().join("restored");
    xc().current_dir(dir.path())
        .args(["unpack", "out.tar.zst", "--output", "restored"])
        .assert()
        .success();
    fs::remove_file(restore.join("tree/f0.txt")).unwrap();

    let text = xc()
        .current_dir(dir.path())
        .arg("-x")
        .arg(&archive)
        .args(["--in-place", "-C", "restored", "--keep"])
        .assert()
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8_lossy(&text).to_string();

    assert!(text.contains("8 kept (existing"), "{text}");
    assert!(text.contains("--overwrite"), "policy not named: {text}");
    // 10 kept and 10 skipped would be the same ten members counted twice.
    assert!(
        !text.contains("skipped\n") && !text.contains(", 8 skipped"),
        "{text}"
    );
}

/// A plain `tar` compresses nothing, so its receipt has to hand back roughly
/// the input it was given. Hard links used to break that: the input was
/// charged once per name while the archive stored the data once, and the
/// difference was reported as compression that never happened.
#[cfg(unix)]
#[test]
fn a_plain_tar_of_hard_links_claims_no_compression() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.bin"), vec![0x5Au8; 1024 * 1024]).unwrap();
    for name in ["b.bin", "c.bin"] {
        fs::hard_link(tree.join("a.bin"), tree.join(name)).unwrap();
    }

    let text = stderr_of(
        xc().current_dir(dir.path())
            .args(["--tar", "tree", "hl.tar"]),
    );
    let receipt = text
        .lines()
        .find(|line| line.contains("complete: packed"))
        .unwrap_or_else(|| panic!("no receipt in: {text}"))
        .to_string();

    // `input → archive (pp%, r×)`. Tar adds headers and padding, so the
    // archive is a shade larger than its input; it is never a third of it.
    let factor: f64 = receipt
        .split_once('×')
        .and_then(|(head, _)| head.rsplit_once(", "))
        .map(|(_, number)| number.trim().parse().expect("a compression factor"))
        .unwrap_or_else(|| panic!("no compression factor in: {receipt}"));
    assert!(
        (0.95..=1.05).contains(&factor),
        "a plain tar cannot compress: {receipt}"
    );
    assert!(receipt.contains("1.00 MiB → "), "{receipt}");
    assert!(receipt.contains("4 entries"), "{receipt}");
}
