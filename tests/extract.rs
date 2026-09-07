use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
// Used only by the shell-pipeline interop case, which is unix-only.
#[cfg(unix)]
use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed_tree(root: &Path) {
    fs::create_dir_all(root.join("sub/empty")).unwrap();
    fs::write(root.join("hello.txt"), b"hello world\n").unwrap();
    fs::write(root.join("sub/nested.txt"), b"nested\n").unwrap();
    fs::write(root.join("zero"), b"").unwrap();
    fs::write(root.join("café.txt"), "naïve\n").unwrap();
    fs::write(root.join("exec.sh"), b"#!/bin/sh\n").unwrap();
    // An executable bit and a symlink are what make this tree interesting, and
    // Windows has neither to seed: no mode bits to set, and creating a symlink
    // needs Developer Mode or an elevated process. The tree is otherwise
    // identical, so the round-trip cases still run there.
    #[cfg(unix)]
    {
        let mut perms = fs::metadata(root.join("exec.sh")).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(root.join("exec.sh"), perms).unwrap();
        symlink("hello.txt", root.join("link_to_hello")).unwrap();
    }
}

/// Open a *directory* with enough access to stamp its times.
///
/// `File::open` is the whole answer on unix. Windows refuses a plain open on a
/// directory -- that needs `FILE_FLAG_BACKUP_SEMANTICS` -- and refuses
/// `SetFileTime` on a handle that did not ask for `FILE_WRITE_ATTRIBUTES`.
/// This is the same pair `archive::extract::open_for_metadata` uses; the test
/// needs it to *seed* the fixture, before xc is involved at all.
fn open_dir_for_times(path: &Path) -> fs::File {
    #[cfg(not(windows))]
    {
        fs::File::open(path).unwrap()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }
}

fn tree_paths(root: &Path) -> Vec<PathBuf> {
    fn rec(dir: &Path, prefix: &Path, out: &mut Vec<PathBuf>) {
        let mut ents: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        ents.sort_by_key(|e| e.file_name());
        for ent in ents {
            let rel = prefix.join(ent.file_name());
            out.push(rel.clone());
            let ft = ent.file_type().unwrap();
            if ft.is_dir() {
                rec(&ent.path(), &rel, out);
            }
        }
    }
    let mut out = Vec::new();
    rec(root, Path::new(""), &mut out);
    out
}

fn assert_trees_equal(a: &Path, b: &Path) {
    let pa = tree_paths(a);
    let pb = tree_paths(b);
    assert_eq!(pa, pb, "path lists differ\n{a:?}: {pa:?}\n{b:?}: {pb:?}");
    for rel in &pa {
        let fa = a.join(rel);
        let fb = b.join(rel);
        let ma = fs::symlink_metadata(&fa).unwrap();
        let mb = fs::symlink_metadata(&fb).unwrap();
        assert_eq!(
            ma.file_type(),
            mb.file_type(),
            "type mismatch for {}",
            rel.display()
        );
        #[cfg(unix)]
        assert_eq!(
            ma.mode() & 0o7777,
            mb.mode() & 0o7777,
            "mode mismatch for {}",
            rel.display()
        );
        if ma.file_type().is_symlink() {
            assert_eq!(fs::read_link(&fa).unwrap(), fs::read_link(&fb).unwrap());
        } else if ma.is_file() {
            assert_eq!(fs::read(&fa).unwrap(), fs::read(&fb).unwrap());
        }
    }
}

fn ustar_file(name: &str, data: &[u8]) -> Vec<u8> {
    ustar_entry(name, data, b'0', "")
}

fn ustar_entry(name: &str, data: &[u8], typeflag: u8, linkname: &str) -> Vec<u8> {
    let mut hdr = [0u8; 512];
    let nb = name.as_bytes();
    hdr[..nb.len()].copy_from_slice(nb);
    hdr[100..108].copy_from_slice(b"0000644\0");
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    let size = format!("{:011o}", data.len());
    hdr[124..135].copy_from_slice(size.as_bytes());
    hdr[135] = 0;
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[156] = typeflag;
    let lb = linkname.as_bytes();
    hdr[157..157 + lb.len()].copy_from_slice(lb);
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(chk.as_bytes());
    let mut out = hdr.to_vec();
    out.extend_from_slice(data);
    let pad = (512 - (data.len() % 512)) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

fn tar_close(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes.extend_from_slice(&[0u8; 1024]);
    bytes
}

#[test]
fn round_trip_tar_zst() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    seed_tree(&folder);

    xc().current_dir(dir.path())
        .args(["-T1", "folder", "out.tar.zst"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-x", "out.tar.zst", "restore"])
        .assert()
        .success();

    assert_trees_equal(&folder, &dir.path().join("restore/folder"));
}

#[test]
fn tar_restores_directory_mtime_after_children() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("nested/file.txt"), b"data").unwrap();
    let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    open_dir_for_times(&source)
        .set_times(fs::FileTimes::new().set_modified(expected))
        .unwrap();

    xc().current_dir(dir.path())
        .args(["source", "archive.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "archive.tar.zst", "restore"])
        .assert()
        .success();

    let restored = fs::metadata(dir.path().join("restore/source"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(
        restored
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_700_000_000
    );
}

#[test]
fn no_preserve_times_leaves_archive_mtime_unapplied() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let input = source.join("old.txt");
    fs::write(&input, b"data").unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::open(&input)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old))
        .unwrap();

    xc().current_dir(dir.path())
        .args(["source", "archive.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "--no-preserve", "times", "archive.tar.zst", "restore"])
        .assert()
        .success();

    let restored = fs::metadata(dir.path().join("restore/source/old.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_ne!(
        restored
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_000_000_000
    );
}

#[test]
fn list_goes_to_stdout() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hi").unwrap();
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-l", "out.tar.zst"])
        .assert()
        .success()
        .stdout(contains("hello.txt"))
        .stdout(contains("folder"));
}

#[test]
fn test_mode_reads_without_writing() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hi").unwrap();
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-t", "out.tar.zst"])
        .assert()
        .success();
    assert!(!dir.path().join("folder/hello.txt.bak").exists());
}

#[test]
fn magic_not_extension() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hi").unwrap();
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    fs::copy(
        dir.path().join("out.tar.zst"),
        dir.path().join("mystery.bin"),
    )
    .unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "mystery.bin", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hi"
    );
}

#[test]
fn zip_slip_dotdot_fails_closed() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("sentinel"), b"preserve me").unwrap();
    let tar = tar_close({
        let mut t = ustar_file("ok.txt", b"safe\n");
        t.extend(ustar_file("../../evil", b"pwned\n"));
        t
    });
    fs::write(dir.path().join("evil.tar"), &tar).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "evil.tar", "dest"])
        .assert()
        .code(4)
        .stderr(contains(".."));

    assert!(!dir.path().join("evil").exists());
    assert!(!dest.join("evil").exists());
    assert!(!dest.join("ok.txt").exists());
    assert_eq!(fs::read(dest.join("sentinel")).unwrap(), b"preserve me");
    let stage_leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".xc-stage-"))
        .collect();
    assert!(
        stage_leftovers.is_empty(),
        "staging left behind: {stage_leftovers:?}"
    );
}

#[test]
fn in_place_still_validates_the_full_member_plan_before_writing() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let tar = tar_close({
        let mut t = ustar_file("ok.txt", b"written before failure\n");
        t.extend(ustar_file("../../evil", b"pwned\n"));
        t
    });
    fs::write(dir.path().join("evil.tar"), &tar).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "--in-place", "evil.tar", "dest"])
        .assert()
        .code(4)
        .stderr(contains("--in-place disables transactional extraction"));
    assert!(!dest.join("ok.txt").exists());
}

#[test]
fn zip_slip_absolute_fails_closed() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let escaped = PathBuf::from(format!("/tmp/xc-zipslip-{}", std::process::id()));
    let _ = fs::remove_file(&escaped);
    let tar = tar_close(ustar_file(escaped.to_str().unwrap(), b"nope\n"));
    fs::write(dir.path().join("abs.tar"), &tar).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "abs.tar", "dest"])
        .assert()
        .code(4)
        .stderr(contains("absolute"));

    assert!(!escaped.exists());
}

#[cfg(unix)]
#[test]
fn commit_refuses_a_symlink_substitution_in_the_destination_tree() {
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    symlink(outside.path(), dest.join("sub")).unwrap();
    let tar = tar_close(ustar_file("sub/payload.txt", b"must stay contained"));
    fs::write(dir.path().join("swap.tar"), tar).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "swap.tar", "dest"])
        .assert()
        .code(3)
        .stderr(contains("Not a directory"));
    assert!(!outside.path().join("payload.txt").exists());
}

/// A member whose parent is a symlink the archive created — even one pointing
/// at a directory safely inside the destination — is refused, not followed.
///
/// The two halves of the restore disagree on purpose. The staging walk
/// resolves a symlinked parent and re-checks containment, so the member is
/// written; the commit walk opens every destination component `O_NOFOLLOW`,
/// so installing it fails closed with `ENOTDIR`. The stricter half wins, and
/// nothing is left behind. `zip_slip_symlink_escape_fails_closed` covers the
/// escaping variant; this pins the contained one, which is the case that could
/// plausibly be "fixed" into following the link.
#[cfg(unix)]
#[test]
fn symlink_parent_in_the_destination_is_refused_even_when_contained() {
    let dir = tempdir().unwrap();
    let mut tar = ustar_entry("real", b"", b'5', "");
    tar.extend(ustar_entry("alias", b"", b'2', "real"));
    tar.extend(ustar_file("alias/one.txt", b"first\n"));
    let tar = tar_close(tar);
    fs::write(dir.path().join("alias.tar"), &tar).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "alias.tar", "dest"])
        .assert()
        .code(3)
        .stderr(contains("Not a directory"));

    // A2: the failed commit leaves no partial tree behind.
    assert!(!dir.path().join("dest/real/one.txt").exists());
    assert!(!dir.path().join("dest/alias/one.txt").exists());
}

#[test]
fn zip_slip_symlink_escape_fails_closed() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let mut tar = ustar_entry("link", b"", b'2', "../..");
    tar.extend(ustar_file("link/pwned", b"pwned\n"));
    let tar = tar_close(tar);
    fs::write(dir.path().join("link.tar"), &tar).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "link.tar", "dest"])
        .assert()
        .code(4);

    assert!(!dir.path().join("pwned").exists());
    assert!(!dir.path().parent().unwrap().join("pwned").exists());
}

/// Restore now copies member data through the `--buf-size` buffer rather than
/// `io::copy`'s fixed 8 KiB one, so the copy loop iterates a variable number
/// of times per member. Restore a member much larger than the buffer, at the
/// smallest buffer accepted and at one larger than the member, and require the
/// bytes back exactly either way.
#[test]
fn restore_is_byte_exact_at_any_buffer_size() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    // Not a multiple of any buffer size under test, so the final short read is
    // exercised too.
    let payload: Vec<u8> = (0..(1 << 20) + 4097).map(|i| (i % 251) as u8).collect();
    fs::write(folder.join("big.bin"), &payload).unwrap();
    fs::write(folder.join("small.txt"), b"tiny\n").unwrap();

    xc().current_dir(dir.path())
        .args(["folder", "buf.tar.zst"])
        .assert()
        .success();

    for (label, args, env) in [
        ("4k flag", vec!["--buf-size", "4k"], None),
        ("8M flag", vec!["--buf-size", "8M"], None),
        ("64k env", vec![], Some("64k")),
    ] {
        let dest = dir.path().join(format!("out-{}", label.replace(' ', "-")));
        let mut cmd = xc();
        cmd.current_dir(dir.path());
        if let Some(value) = env {
            cmd.env("XC_BUF_SIZE", value);
        }
        cmd.args(["-x", "buf.tar.zst"])
            .arg(&dest)
            .args(&args)
            .assert()
            .success();
        assert_eq!(
            fs::read(dest.join("folder/big.bin")).unwrap(),
            payload,
            "{label} restored the large member intact"
        );
        assert_eq!(
            fs::read(dest.join("folder/small.txt")).unwrap(),
            b"tiny\n",
            "{label} restored the small member intact"
        );
    }
}

#[test]
fn truncated_archive_is_corrupt() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hi").unwrap();
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    let data = fs::read(dir.path().join("out.tar.zst")).unwrap();
    fs::write(
        dir.path().join("bad.tar.zst"),
        &data[..(data.len() / 2).max(8)],
    )
    .unwrap();
    xc().current_dir(dir.path())
        .args(["-t", "bad.tar.zst"])
        .assert()
        .code(4);
}

#[test]
fn raw_zst_round_trip() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("blob.bin"), b"raw bytes").unwrap();
    xc().current_dir(dir.path())
        .args(["--zstd", "-3", "blob.bin", "blob.bin.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "blob.bin.zst", "out"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out/blob.bin")).unwrap(),
        b"raw bytes"
    );
}

#[test]
fn extract_keeps_existing_paths_by_default() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    seed_tree(&folder);
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();

    let existing = dir.path().join("restore/folder/hello.txt");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, b"newer local copy\n").unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "out.tar.zst", "restore"])
        .assert()
        .code(2)
        .stderr(contains("existing file kept"));

    assert_eq!(fs::read(&existing).unwrap(), b"newer local copy\n");
    assert_eq!(
        fs::read(dir.path().join("restore/folder/sub/nested.txt")).unwrap(),
        b"nested\n"
    );
}

#[test]
fn overwrite_replaces_existing_file_but_not_a_non_empty_directory() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    seed_tree(&folder);
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();

    let existing = dir.path().join("restore/folder/hello.txt");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, b"old local copy\n").unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "--overwrite", "out.tar.zst", "restore"])
        .assert()
        .success();
    assert_eq!(fs::read(&existing).unwrap(), b"hello world\n");

    let blocked = dir.path().join("restore/folder/zero");
    fs::remove_file(&blocked).unwrap();
    fs::create_dir_all(&blocked).unwrap();
    fs::write(blocked.join("keep"), b"do not remove").unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "--overwrite", "out.tar.zst", "restore"])
        .assert()
        .code(2)
        .stderr(contains("existing non-empty directory kept"));
    assert_eq!(fs::read(blocked.join("keep")).unwrap(), b"do not remove");
}

#[test]
fn overwrite_if_newer_keeps_a_newer_destination() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    seed_tree(&folder);
    let source = folder.join("hello.txt");
    fs::File::open(&source)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(120))
        .unwrap();
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();

    let existing = dir.path().join("restore/folder/hello.txt");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, b"newer local copy\n").unwrap();
    fs::File::open(&existing)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "--overwrite-if-newer", "out.tar.zst", "restore"])
        .assert()
        .code(2)
        .stderr(contains("as new or newer"));
    assert_eq!(fs::read(&existing).unwrap(), b"newer local copy\n");
}

#[test]
fn fail_on_conflict_stops_extraction_with_exit_2() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    seed_tree(&folder);
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();

    let existing = dir.path().join("restore/folder/hello.txt");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, b"keep me\n").unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "--fail-on-conflict", "out.tar.zst", "restore"])
        .assert()
        .code(2)
        .stderr(contains("conflict at"));
    assert_eq!(fs::read(&existing).unwrap(), b"keep me\n");
}

/// Needs a host symlink both to seed the conflict and to read the outcome
/// back, so unix only.
#[cfg(unix)]
#[test]
fn link_conflicts_are_kept_or_replaced_by_the_selected_policy() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    seed_tree(&folder);
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();

    let link = dir.path().join("restore/folder/link_to_hello");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink("local-target", &link).unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "out.tar.zst", "restore"])
        .assert()
        .code(2)
        .stderr(contains("existing link kept"));
    assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("local-target"));

    xc().current_dir(dir.path())
        .args(["-x", "--overwrite", "out.tar.zst", "restore"])
        .assert()
        .success();
    assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("hello.txt"));
}

#[test]
fn raw_extract_uses_the_same_default_and_keeps_force_compatibility() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("blob.bin"), b"archive bytes").unwrap();
    xc().current_dir(dir.path())
        .args(["blob.bin", "blob.bin.zst"])
        .assert()
        .success();
    let out = dir.path().join("out/blob.bin");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    fs::write(&out, b"local bytes").unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "blob.bin.zst", "out"])
        .assert()
        .code(2)
        .stderr(contains("existing file kept"));
    assert_eq!(fs::read(&out).unwrap(), b"local bytes");

    xc().current_dir(dir.path())
        .args(["-x", "--force", "blob.bin.zst", "out"])
        .assert()
        .success();
    assert_eq!(fs::read(&out).unwrap(), b"archive bytes");
}

#[test]
fn corrupt_raw_stream_never_materializes_a_partial_output_by_default() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("blob.bin"), vec![b'x'; 64 * 1024]).unwrap();
    xc().current_dir(dir.path())
        .args(["blob.bin", "blob.bin.zst"])
        .assert()
        .success();
    let bytes = fs::read(dir.path().join("blob.bin.zst")).unwrap();
    fs::write(dir.path().join("broken.zst"), &bytes[..bytes.len() / 2]).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "broken.zst", "out"])
        .assert()
        .code(4);
    assert!(!dir.path().join("out/broken").exists());
}

/// Drives a POSIX shell pipeline (`tar cf - | zstd`), so unix only.
#[cfg(unix)]
#[test]
fn system_tar_zstd_opens_with_xc() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"from tar\n").unwrap();
    let status = StdCommand::new("sh")
        .args(["-c", "tar cf - folder | zstd -q -3 -o sys.tar.zst"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    if !status.success() {
        return;
    }
    xc().current_dir(dir.path())
        .args(["-l", "sys.tar.zst"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));
    xc().current_dir(dir.path())
        .args(["-x", "sys.tar.zst", "fromsys"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("fromsys/folder/hello.txt")).unwrap(),
        b"from tar\n"
    );
}

/// S1: reading an archive must not be capped by temporary space.
///
/// `list`, `check`, `info` and `unpack` used to spool the whole decoded tar to
/// a temporary file and read it twice, which capped every one of them at 8 GiB
/// of decoded content — `xc` could produce archives it then refused to read.
/// This packs a tree that decodes to ~9 GiB and round-trips it.
///
/// Ignored by default: it writes ~18 GiB and takes about a minute. Run with
/// `cargo test --release --test extract -- --ignored decodes_larger_than`.
#[test]
#[ignore = "writes ~18 GiB; run explicitly"]
fn decodes_larger_than_the_old_eight_gib_ceiling() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    // Highly compressible, so the archive stays tiny while the decoded tar is
    // far past the old ceiling.
    let chunk = vec![b'a'; 64 * 1024 * 1024];
    for i in 0..144 {
        fs::write(src.join(format!("f{i:03}.dat")), &chunk).unwrap();
    }

    let archive = dir.path().join("big.tar.zst");
    xc().current_dir(dir.path())
        .args(["pack", "src", "big.tar.zst", "-q", "--level", "3"])
        .assert()
        .success();

    // Each of these previously failed with exit 4.
    xc().current_dir(dir.path())
        .args(["list", "big.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["check", "big.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["info", "big.tar.zst"])
        .assert()
        .success();

    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    xc().current_dir(dir.path())
        .args(["unpack", "big.tar.zst", "--output", "out", "-q"])
        .assert()
        .success();
    assert_eq!(
        fs::read(out.join("src").join("f000.dat")).unwrap().len(),
        chunk.len()
    );
    assert!(archive.exists());
}

/// An in-place restore validates the whole archive first, which needs to read
/// it twice. stdin cannot be re-read, so the combination is refused with a
/// pointer at the staged restore rather than silently reintroducing a spool.
#[test]
fn in_place_from_stdin_is_refused_with_guidance() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), b"hi").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "src", "a.tar", "-q"])
        .assert()
        .success();

    let archive = fs::read(dir.path().join("a.tar")).unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir(&dest).unwrap();
    xc().current_dir(&dest)
        .args(["-x", "-", "--here"])
        .write_stdin(archive)
        .assert()
        .failure()
        .stderr(contains("--here"));
}
