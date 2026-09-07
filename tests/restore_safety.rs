//! Restore-side correctness the review of backlog v3 turned up: what an
//! archive is allowed to say about the directory it lands in, what the smart
//! destination owes the folder it restores, and which entries are content at
//! all.
//!
//! Fixtures are hand-rolled where the shape cannot come from `xc pack` — a
//! hostile mode on an archive's own root, and a pax global header.

use assert_cmd::Command;
use std::fs;
// Only the unix-only mode/mtime helpers take a path by reference.
#[cfg(unix)]
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// A 512-byte ustar header plus its data blocks, with the mode and typeflag
/// under the caller's control.
fn tar_member(out: &mut Vec<u8>, name: &str, typeflag: u8, mode: u32, data: &[u8], mtime: u64) {
    assert!(name.len() < 100, "test writer takes short names");
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    let field = |header: &mut [u8], at: usize, value: &str| {
        header[at..at + value.len()].copy_from_slice(value.as_bytes());
    };
    field(&mut header, 100, &format!("{:07o} ", mode));
    field(&mut header, 108, "0000000 ");
    field(&mut header, 116, "0000000 ");
    field(&mut header, 124, &format!("{:011o} ", data.len()));
    field(&mut header, 136, &format!("{mtime:011o} "));
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar ");
    header[148..156].copy_from_slice(b"        ");
    let sum: u32 = header.iter().map(|b| *b as u32).sum();
    field(&mut header, 148, &format!("{sum:06o}\0 "));
    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(512) {
        out.push(0);
    }
}

fn tar_end(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0u8; 1024]);
}

/// A pax record: `<total length> <key>=<value>\n`, where the length counts
/// its own digits.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let mut len = key.len() + value.len() + 3;
    loop {
        let total = len.to_string().len() + key.len() + value.len() + 3;
        if total == len {
            break;
        }
        len = total;
    }
    format!("{len} {key}={value}\n").into_bytes()
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

// Read only by the mode/mtime cases below, all of which are unix-only.
#[cfg(unix)]
fn mtime_of(path: &Path) -> std::time::SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

#[cfg(unix)]
fn epoch(seconds: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
}

/// The archive's own `./` root describes the directory the caller pointed at,
/// not a member inside it. Its mtime is fidelity and still lands; its *mode*
/// is not the archive's to set — a `./` stored 0000 used to lock the restore
/// root, leave the run at exit 3, and under `--here` lock the caller's own
/// working directory.
#[test]
#[cfg(unix)]
fn a_hostile_root_entry_cannot_change_the_destination_mode() {
    let dir = tempdir().unwrap();
    let mut tar = Vec::new();
    tar_member(&mut tar, "./", b'5', 0o000, &[], 946684800);
    tar_member(&mut tar, "./photos", b'5', 0o755, &[], 946684800);
    tar_member(&mut tar, "./photos/a.txt", b'0', 0o644, b"hi", 946684800);
    tar_end(&mut tar);
    let archive = dir.path().join("mode0.tar");
    fs::write(&archive, &tar).unwrap();

    let out = xc()
        .current_dir(dir.path())
        .args(["unpack", "mode0.tar", "--output", "dest"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "restore must succeed:\n{stderr}"
    );

    let dest = dir.path().join("dest");
    assert_ne!(
        mode_of(&dest),
        0o000,
        "the archive set the destination mode"
    );
    assert!(
        dest.join("photos/a.txt").is_file(),
        "content must be reachable:\n{stderr}"
    );
    // The mtime is the half U8 asked for, and it still arrives.
    assert_eq!(
        mtime_of(&dest),
        epoch(946684800),
        "the root entry's mtime still lands on the destination"
    );
}

/// `--here` restores into a directory the caller is standing in, so the same
/// rule matters more: the working directory must stay usable.
#[test]
#[cfg(unix)]
fn a_hostile_root_entry_cannot_lock_the_working_directory() {
    let dir = tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    let mut tar = Vec::new();
    tar_member(&mut tar, "./", b'5', 0o000, &[], 946684800);
    tar_member(&mut tar, "./a.txt", b'0', 0o644, b"hi", 946684800);
    tar_end(&mut tar);
    fs::write(work.join("mode0.tar"), &tar).unwrap();

    let out = xc()
        .current_dir(&work)
        .args(["unpack", "mode0.tar", "--here"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "restore must succeed:\n{stderr}"
    );
    assert_ne!(mode_of(&work), 0o000, "the archive locked the caller's cwd");
    assert!(work.join("a.txt").is_file(), "content must be reachable");
}

/// A directory member really stored 0000 is content, and restores as itself.
/// It used to fail the whole run with EACCES: the mode was applied and then
/// the mtime tried to reopen the directory the mode had just closed.
#[test]
#[cfg(unix)]
fn a_mode_0000_directory_member_restores_with_its_mode_and_mtime() {
    let dir = tempdir().unwrap();
    let mut tar = Vec::new();
    tar_member(&mut tar, "t/", b'5', 0o755, &[], 946684800);
    tar_member(&mut tar, "t/locked/", b'5', 0o000, &[], 946684800);
    tar_member(&mut tar, "t/a.txt", b'0', 0o644, b"hi", 946684800);
    tar_end(&mut tar);
    let archive = dir.path().join("locked.tar");
    fs::write(&archive, &tar).unwrap();

    let out = xc()
        .current_dir(dir.path())
        .args(["unpack", "locked.tar", "--output", "dest"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(
        out.status.code(),
        Some(0),
        "restore must succeed:\n{stderr}"
    );

    let locked = dir.path().join("dest/t/locked");
    assert_eq!(mode_of(&locked), 0o000, "the member's own mode is fidelity");
    assert_eq!(mtime_of(&locked), epoch(946684800));
    // Leave the tree removable.
    fs::set_permissions(&locked, fs::metadata(dir.path()).unwrap().permissions()).unwrap();
}

/// U9's headline round trip is `photos/` back as `photos/` — including the
/// folder's own mode and mtime. The smart strip drops that directory as a
/// member, so it used to arrive with a default mode and today's clock.
#[test]
#[cfg(unix)]
fn the_smart_destination_keeps_the_folders_own_metadata() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("photos");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a.jpg"), b"jpeg\n").unwrap();
    fs::set_permissions(
        &source,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .unwrap();
    let stamp = epoch(946684800);
    fs::File::open(&source)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(stamp))
        .unwrap();
    let want_mode = mode_of(&source);

    xc().current_dir(dir.path())
        .args(["pack", "photos/", "-q"])
        .assert()
        .success();
    fs::rename(&source, dir.path().join("photos-src")).unwrap();
    xc().current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "-q"])
        .assert()
        .success();

    let restored = dir.path().join("photos");
    assert!(restored.join("a.jpg").is_file(), "the smart rule applied");
    assert_eq!(mode_of(&restored), want_mode, "the folder's mode came back");
    assert_eq!(mtime_of(&restored), stamp, "the folder's mtime came back");
}

/// A pax *global* header describes the archive, not a member. `git archive`
/// writes one, and it used to be listed, counted, restored as a file called
/// `pax_global_header`, and counted as a second top level — which kept every
/// `git archive` tarball away from U9's smart destination.
#[test]
fn a_pax_global_header_is_not_a_member() {
    let dir = tempdir().unwrap();
    let mut tar = Vec::new();
    let record = pax_record("comment", "0123456789abcdef");
    tar_member(
        &mut tar,
        "pax_global_header",
        b'g',
        0o644,
        &record,
        946684800,
    );
    tar_member(&mut tar, "photos/", b'5', 0o755, &[], 946684800);
    tar_member(&mut tar, "photos/a.jpg", b'0', 0o644, b"jpeg\n", 946684800);
    tar_end(&mut tar);
    let archive = dir.path().join("g.tar");
    fs::write(&archive, &tar).unwrap();

    let listed = xc()
        .current_dir(dir.path())
        .args(["list", "g.tar"])
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&listed.stdout).to_string();
    assert!(
        !names.contains("pax_global_header"),
        "the global header is not a line in the listing:\n{names}"
    );

    xc().current_dir(dir.path())
        .args(["unpack", "g.tar", "-q"])
        .assert()
        .success();
    assert!(
        !dir.path().join("photos/pax_global_header").exists()
            && !dir.path().join("g/pax_global_header").exists(),
        "the global header must not be written to disk"
    );
    // One top level, so the smart destination applies: `photos/`, not `g/`.
    assert!(
        dir.path().join("photos/a.jpg").is_file(),
        "a git-archive tarball takes the smart destination"
    );
}

/// `-C` is applied by several passes — validation, the U14 preview, the
/// restore. A relative one applied twice resolves against the directory just
/// entered, so this failed with "sub: No such file or directory" on every
/// terminal and every dry run.
#[test]
fn a_relative_chdir_survives_the_preview_and_the_restore() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("photos");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a.jpg"), b"jpeg\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "photos/", "-q"])
        .assert()
        .success();
    let archive = dir.path().join("photos.tar.zst");
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::create_dir(dir.path().join("sub2")).unwrap();

    // The dry run runs validation and the preview back to back.
    let out = xc()
        .current_dir(dir.path())
        .args(["-x", "--dry-run", "-C", "sub", archive.to_str().unwrap()])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(0), "dry run under -C:\n{stderr}");
    assert!(!stderr.contains("No such file"), "{stderr}");

    let out = xc()
        .current_dir(dir.path())
        .args(["-x", "-C", "sub2", archive.to_str().unwrap()])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(0), "restore under -C:\n{stderr}");
    assert!(
        dir.path().join("sub2/photos/a.jpg").is_file(),
        "the restore landed inside -C:\n{stderr}"
    );
}

/// `--no-junk` drops junk the caller would otherwise have restored. Counting
/// junk that was never selected turned a clean one-file restore into "6
/// skipped" and exit 2.
#[test]
fn no_junk_counts_only_what_the_selection_asked_for() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.txt"), b"a\n").unwrap();
    fs::write(tree.join("b.txt"), b"b\n").unwrap();
    fs::write(tree.join(".DS_Store"), b"junk\n").unwrap();
    fs::write(tree.join("Thumbs.db"), b"junk\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--include-junk", "-q"])
        .assert()
        .success();

    // A selection that never named the junk reports nothing skipped.
    let out = xc()
        .current_dir(dir.path())
        .args([
            "unpack",
            "tree.tar.zst",
            "--output",
            "one",
            "--no-junk",
            "--only",
            "tree/a.txt",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(0), "selective restore:\n{stderr}");
    assert!(
        !stderr.contains("skipped"),
        "nothing was skipped:\n{stderr}"
    );

    // A full restore still reports the junk it dropped, and still exits 2.
    let out = xc()
        .current_dir(dir.path())
        .args(["unpack", "tree.tar.zst", "--output", "all", "--no-junk"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2), "full restore:\n{stderr}");
    assert!(stderr.contains("skipped"), "junk is reported:\n{stderr}");
}

/// `--only` is a positive selection, so a pattern that matches nothing is a
/// mistake. It used to restore nothing and exit 0 — which is how an exact
/// name containing glob syntax vanished silently.
#[test]
fn only_refuses_a_pattern_that_matches_nothing() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a[1].txt"), b"a\n").unwrap();
    fs::write(tree.join("b.txt"), b"b\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "tree", "-q"])
        .assert()
        .success();

    let out = xc()
        .current_dir(dir.path())
        .args([
            "unpack",
            "tree.tar.zst",
            "--output",
            "dest",
            "--only",
            "tree/a[1].txt",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(1), "must refuse:\n{stderr}");
    assert!(
        stderr.contains("no archive member matched 'tree/a[1].txt'"),
        "names the pattern:\n{stderr}"
    );
    assert!(
        stderr.contains("--member"),
        "points at the literal spelling:\n{stderr}"
    );

    // The escape hatch it names really does reach the file.
    xc().current_dir(dir.path())
        .args(["-x", "tree.tar.zst", "literal", "--member", "tree/a[1].txt"])
        .assert()
        .success();
    assert!(dir.path().join("literal/tree/a[1].txt").is_file());

    // A glob that does match is unaffected.
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "tree.tar.zst",
            "--output",
            "globbed",
            "--only",
            "tree/*.txt",
            "-q",
        ])
        .assert()
        .success();
    assert!(dir.path().join("globbed/tree/b.txt").is_file());
}

/// Classic `--include` is a filter, not a request: a no-match stays a silent
/// success, so scripts that sweep many archives are unchanged.
#[test]
fn classic_include_still_allows_a_no_match() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.txt"), b"a\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "tree", "-q"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "tree.tar.zst", "dest", "--include", "nothing/*"])
        .assert()
        .success();
}

/// `--stats=MODE` on the job surface: classic `--stats` requires the value in
/// the same token, so forwarding it as two made the mode a source path and
/// the run died with "phases: No such file or directory".
#[test]
fn pack_forwards_the_stats_mode() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.txt"), b"a\n").unwrap();

    let out = xc()
        .current_dir(dir.path())
        .args(["pack", "tree", "--output", "s.tar.zst", "--stats=phases"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        !stderr.contains("No such file"),
        "the mode is not a source:\n{stderr}"
    );
    assert!(
        stderr.contains("stats: phases:"),
        "the mode asked for the phase breakdown:\n{stderr}"
    );

    // The whole point of the round trip is that both surfaces agree.
    let classic = xc()
        .current_dir(dir.path())
        .args(["-c", "--zstd", "tree", "c.tar.zst", "--stats=phases"])
        .output()
        .unwrap();
    let classic = String::from_utf8_lossy(&classic.stderr).to_string();
    let count = |text: &str| text.lines().filter(|l| l.starts_with("stats:")).count();
    assert_eq!(
        count(&stderr),
        count(&classic),
        "job and classic must print the same stats blocks:\n{stderr}\n---\n{classic}"
    );
}
