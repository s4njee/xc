#![cfg(unix)]

//! A11 — link fidelity across formats: hard links, symlinks, and the
//! `--links` policy for containers that cannot represent them natively.

use assert_cmd::Command;
use predicates::str::contains;
use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn inode_of(path: &Path) -> (u64, u64) {
    let meta = fs::metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

fn seed_tree(dir: &Path) {
    fs::create_dir(dir).unwrap();
    fs::write(dir.join("hello.txt"), b"hello world\n").unwrap();
    symlink("hello.txt", dir.join("relative-link")).unwrap();
    symlink("../hello.txt", dir.join("sub")).unwrap();
    fs::create_dir(dir.join("nest")).unwrap();
    symlink("hello.txt", dir.join("nest/deep-link")).unwrap();
}

#[test]
fn tar_round_trips_hard_links_as_one_inode() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), b"shared payload\n").unwrap();
    fs::hard_link(src.join("a.txt"), src.join("b.txt")).unwrap();

    xc().current_dir(dir.path())
        .args(["--tar", "src", "links.tar"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-x", "links.tar", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore").join("src");
    assert_eq!(
        fs::read(restored.join("a.txt")).unwrap(),
        fs::read(restored.join("b.txt")).unwrap()
    );
    // Restored hard links must share an inode exactly as the sources did.
    assert_eq!(
        inode_of(&restored.join("a.txt")),
        inode_of(&restored.join("b.txt"))
    );
    assert_eq!(
        fs::metadata(restored.join("a.txt")).unwrap().nlink(),
        fs::metadata(src.join("a.txt")).unwrap().nlink()
    );
}

#[test]
fn tar_round_trips_relative_symlinks() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    seed_tree(&src);

    xc().current_dir(dir.path())
        .args(["src", "links.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "links.tar", "restore"])
        .assert()
        .success();

    for (link, target) in [
        ("relative-link", "hello.txt"),
        ("sub", "../hello.txt"),
        ("nest/deep-link", "hello.txt"),
    ] {
        let restored = dir.path().join("restore/src").join(link);
        assert_eq!(
            fs::read_link(&restored).unwrap(),
            Path::new(target),
            "{link} target"
        );
        assert!(
            fs::symlink_metadata(&restored)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}

/// A tar archive whose symlink target would escape the destination must be
/// rejected by the extraction safety policy.
#[test]
fn escaping_or_absolute_symlink_targets_fail_closed() {
    let dir = tempdir().unwrap();
    for (name, target, fragment) in [
        ("escape", "../outside", "escapes"),
        ("abs", "/etc/passwd", "absolute"),
        ("win-abs", "C:\\outside", "absolute"),
        ("unc", "\\\\server\\share", "absolute"),
    ] {
        let archive = dir.path().join(format!("{name}.tar"));
        let mut builder = tar::Builder::new(File::create(&archive).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        builder.append_link(&mut header, name, target).unwrap();
        builder.finish().unwrap();

        xc().current_dir(dir.path())
            .args(["-x", &format!("{name}.tar"), &format!("out-{name}")])
            .assert()
            .code(4)
            .stderr(contains(fragment));
        assert!(
            !dir.path().join(format!("out-{name}/{name}")).exists(),
            "{name} must not be materialized"
        );
    }
}

/// A symlink that stays inside the destination, even via `..`, restores.
#[test]
fn dotdot_symlink_inside_destination_restores() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::create_dir(src.join("d")).unwrap();
    fs::write(src.join("d/file.txt"), b"inside\n").unwrap();
    symlink("../d/file.txt", src.join("up-link")).unwrap();

    xc().current_dir(dir.path())
        .args(["src", "links.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "links.tar", "restore"])
        .assert()
        .success();
    let restored = dir.path().join("restore/src");
    assert_eq!(
        fs::read_link(restored.join("up-link")).unwrap(),
        Path::new("../d/file.txt")
    );
    assert!(fs::read(restored.join("d/file.txt")).is_ok());
}

/// A hard link whose target member appears later in the archive (a foreign
/// archive layout) must still resolve.
#[test]
fn forward_referencing_hard_links_resolve() {
    let dir = tempdir().unwrap();
    let source_path = dir.path().join("payload.txt");
    fs::write(&source_path, b"payload\n").unwrap();
    let source_meta = fs::metadata(&source_path).unwrap();
    let archive = dir.path().join("forward.tar");
    {
        let file = File::create(&archive).unwrap();
        let mut builder = tar::Builder::new(file);
        // Hard-link member `b.txt -> a.txt` appears before its target.
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Link);
        link.set_size(0);
        link.set_mode(0o644);
        link.set_mtime(0);
        link.set_uid(0);
        link.set_gid(0);
        builder.append_link(&mut link, "b.txt", "a.txt").unwrap();
        let mut file_h = tar::Header::new_gnu();
        file_h.set_entry_type(tar::EntryType::Regular);
        file_h.set_metadata(&source_meta);
        builder
            .append_data(&mut file_h, "a.txt", b"payload\n".as_slice())
            .unwrap();
        builder.finish().unwrap();
    }

    xc().current_dir(dir.path())
        .args(["-x", "forward.tar", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore");
    assert_eq!(
        inode_of(&restored.join("a.txt")),
        inode_of(&restored.join("b.txt"))
    );
}

#[test]
fn broken_symlinks_archive_without_dereferencing() {
    for (flag, ext) in [("--tar", "tar"), ("--zip", "zip")] {
        let dir = tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir(&src).unwrap();
        symlink("does-not-exist.txt", src.join("broken")).unwrap();

        let archive = format!("links.{ext}");
        xc().current_dir(dir.path())
            .arg(flag)
            .args(["src"])
            .arg(&archive)
            .assert()
            .success();

        xc().current_dir(dir.path())
            .args(["-x", &archive, "restore"])
            .assert()
            .success();

        let restored = dir.path().join("restore/src/broken");
        assert_eq!(
            fs::read_link(&restored).unwrap(),
            Path::new("does-not-exist.txt"),
            "{ext} preserved the link itself"
        );
        assert!(
            !restored.exists(),
            "{ext} must not dereference a broken link"
        );
    }
}

#[test]
fn dereference_cycle_fails_clearly() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    symlink("b", src.join("a")).unwrap();
    symlink("a", src.join("b")).unwrap();

    xc().current_dir(dir.path())
        .args(["--dereference", "src", "cycle.tar"])
        .assert()
        .code(1)
        .stderr(contains("cycle"));
}

// --links policy -------------------------------------------------------------

#[test]
fn sevenz_rejects_symlinks_by_default_with_an_escape_hatch() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("real.txt"), b"payload").unwrap();
    symlink("real.txt", src.join("link")).unwrap();

    // fail (default): create refuses.
    xc().current_dir(dir.path())
        .args(["--7z", "src", "out.7z"])
        .assert()
        .code(1)
        .stderr(contains("--links"));

    // skip: create reports a partial outcome and stores no link.
    xc().current_dir(dir.path())
        .args(["--7z", "--links", "skip", "src", "out-skip.7z"])
        .assert()
        .code(2)
        .stderr(contains("skipped"));
    xc().current_dir(dir.path())
        .args(["-x", "out-skip.7z", "restore-skip"])
        .assert()
        .success();
    assert!(dir.path().join("restore-skip/src/real.txt").is_file());
    assert!(!dir.path().join("restore-skip/src/link").exists());

    // dereference: the target content is stored under the link's name.
    xc().current_dir(dir.path())
        .args(["--7z", "--links", "dereference", "src", "out-deref.7z"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "out-deref.7z", "restore-deref"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore-deref/src/link")).unwrap(),
        b"payload"
    );
}

#[test]
fn zip_applies_link_policy_to_hard_links() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), b"same data").unwrap();
    fs::hard_link(src.join("a.txt"), src.join("b.txt")).unwrap();

    // ZIP cannot represent hard links: default policy fails the create.
    xc().current_dir(dir.path())
        .args(["--zip", "src", "out.zip"])
        .assert()
        .code(1)
        .stderr(contains("--links"));

    // skip keeps only the first occurrence.
    xc().current_dir(dir.path())
        .args(["--zip", "--links", "skip", "src", "out-skip.zip"])
        .assert()
        .code(2);
    xc().current_dir(dir.path())
        .args(["-x", "out-skip.zip", "restore-skip"])
        .assert()
        .success();
    assert!(dir.path().join("restore-skip/src/a.txt").is_file());
    assert!(!dir.path().join("restore-skip/src/b.txt").exists());

    // dereference archives both paths as independent copies.
    xc().current_dir(dir.path())
        .args(["--zip", "--links", "dereference", "src", "out-deref.zip"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "out-deref.zip", "restore-deref"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore-deref/src/a.txt")).unwrap(),
        fs::read(dir.path().join("restore-deref/src/b.txt")).unwrap(),
    );
}

#[test]
fn tar_is_unaffected_by_link_policy() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), b"same data").unwrap();
    fs::hard_link(src.join("a.txt"), src.join("b.txt")).unwrap();
    symlink("a.txt", src.join("link")).unwrap();

    // tar stores links natively, so every policy leaves the archive intact.
    for mode in ["fail", "skip", "dereference"] {
        let archive = format!("out-{mode}.tar");
        xc().current_dir(dir.path())
            .args(["--tar", "--links", mode, "src", &archive])
            .assert()
            .success();
        let restore = format!("restore-{mode}");
        xc().current_dir(dir.path())
            .args(["-x", &archive, &restore])
            .assert()
            .success();
        let r = dir.path().join(&restore).join("src");
        assert_eq!(
            inode_of(&r.join("a.txt")),
            inode_of(&r.join("b.txt")),
            "{mode}"
        );
        assert_eq!(fs::read_link(r.join("link")).unwrap(), Path::new("a.txt"));
    }
}

/// A hard link's data is written once, so the bar's total and the receipt's
/// input both count it once. Counting it per name stalls the bar near `1/N`
/// and hands a plain tar a compression ratio it did not earn (U1/U3/U4).
#[test]
fn hard_linked_data_is_counted_once_by_the_display_and_the_receipt() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    // A round megabyte, so both the honest total and the inflated one have
    // exact spellings to look for.
    fs::write(src.join("a.bin"), vec![0xA5u8; 1024 * 1024]).unwrap();
    fs::hard_link(src.join("a.bin"), src.join("b.bin")).unwrap();
    fs::hard_link(src.join("a.bin"), src.join("c.bin")).unwrap();

    let out = xc()
        .current_dir(dir.path())
        .args(["--tar", "src", "hl.tar", "--progress", "bar"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8_lossy(&out).to_string();

    // Three names, one copy of the data: nothing on stderr may claim 3 MiB.
    assert!(!text.contains("3.00 MiB"), "inflated total: {text}");
    // The receipt reports the input the archive actually holds, and says so
    // as a ratio a plain tar can honestly claim.
    assert!(text.contains("1.00 MiB → "), "{text}");
    assert!(text.contains("1.00×"), "{text}");
    // Every name is still a member: `src`, plus three files.
    assert!(text.contains("4 entries"), "{text}");
}

#[test]
fn link_policy_flags_are_validated() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("f.txt"), b"x").unwrap();

    // Unknown mode is a clap error.
    xc().current_dir(dir.path())
        .args(["--tar", "--links", "explode", "f.txt", "o.tar"])
        .assert()
        .code(1);

    // Extract mode rejects the flag.
    fs::write(dir.path().join("o.tar"), b"junk").unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "--links", "skip", "o.tar", "out"])
        .assert()
        .code(1)
        .stderr(contains("only valid when creating"));

    // --links skip cannot be combined with --remove.
    xc().current_dir(dir.path())
        .args(["--remove", "--links", "skip", "--force", "f.txt", "o2.tar"])
        .assert()
        .code(1)
        .stderr(contains("--links skip cannot be used with --remove"));
}
