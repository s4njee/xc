use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::process::{Command as StdCommand, Stdio};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// Whether a system tool this case compares against is installed.
///
/// The point of these cases is that xc's output agrees with the platform's own
/// tools, not that the tools are present: a Windows runner has `tar.exe` but
/// no `zstd`, `gzip` or `xz`. Where the tool is missing the case reports that
/// and returns, rather than failing for a reason that has nothing to do with
/// xc. On unix, where all of them are installed, nothing changes.
fn have_tool(tool: &str) -> bool {
    StdCommand::new(tool)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn skip_without(tools: &[&str]) -> bool {
    for tool in tools {
        if !have_tool(tool) {
            eprintln!("skipping: `{tool}` is not installed on this system");
            return true;
        }
    }
    false
}

fn list_tar_zst(dir: &std::path::Path, archive: &str) -> String {
    let mut zstd = StdCommand::new("zstd")
        .args(["-d", "-c", archive])
        .current_dir(dir)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn zstd");
    let tar = StdCommand::new("tar")
        .args(["tf", "-"])
        .stdin(zstd.stdout.take().expect("zstd stdout"))
        .output()
        .expect("tar tf");
    let zstd_status = zstd.wait().expect("wait zstd");
    assert!(zstd_status.success(), "zstd -d failed: {zstd_status}");
    assert!(
        tar.status.success(),
        "tar tf failed: {}",
        String::from_utf8_lossy(&tar.stderr)
    );
    String::from_utf8_lossy(&tar.stdout).into_owned()
}

fn seed_folder(dir: &std::path::Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hello world\n").unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

#[test]
fn reference_command_readable_by_system_zstd_and_tar() {
    if skip_without(&["zstd", "tar"]) {
        return;
    }
    let dir = tempdir().unwrap();
    seed_folder(dir.path());

    xc().current_dir(dir.path())
        .args(["--zstd", "-19", "-T0", "folder", "file.tar.zst"])
        .assert()
        .success()
        .stdout("");

    let archive = dir.path().join("file.tar.zst");
    assert!(archive.is_file(), "archive was not created");
    assert!(
        archive.metadata().unwrap().len() > 4,
        "archive is too small"
    );

    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("xc-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp file left behind: {leftovers:?}");

    let listing = list_tar_zst(dir.path(), "file.tar.zst");
    assert!(listing.contains("hello.txt"), "{listing}");
    assert!(listing.contains("nested.txt"), "{listing}");
}

#[test]
fn infer_tar_zst_from_extension() {
    if skip_without(&["zstd", "tar"]) {
        return;
    }
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    let listing = list_tar_zst(dir.path(), "out.tar.zst");
    assert!(listing.contains("hello.txt"), "{listing}");
}

#[test]
fn refuses_to_clobber_without_force() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    fs::write(dir.path().join("file.tar.zst"), b"existing").unwrap();
    xc().current_dir(dir.path())
        .args(["--zstd", "-3", "folder", "file.tar.zst"])
        .assert()
        .code(1)
        .stderr(contains("already exists"));
    assert_eq!(
        fs::read(dir.path().join("file.tar.zst")).unwrap(),
        b"existing"
    );
}

#[test]
fn force_overwrites() {
    if skip_without(&["zstd", "tar"]) {
        return;
    }
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    fs::write(dir.path().join("file.tar.zst"), b"existing").unwrap();
    xc().current_dir(dir.path())
        .args(["--zstd", "-3", "--force", "folder", "file.tar.zst"])
        .assert()
        .success();
    let listing = list_tar_zst(dir.path(), "file.tar.zst");
    assert!(listing.contains("hello.txt"), "{listing}");
}

#[test]
fn missing_source_is_io_error() {
    let dir = tempdir().unwrap();
    xc().current_dir(dir.path())
        .args(["nope", "out.tar.zst"])
        .assert()
        .code(3)
        .stderr(contains("nope"));
}

#[test]
fn dest_directory_refused() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    fs::create_dir(dir.path().join("out.tar.zst")).unwrap();
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .code(1)
        .stderr(contains("is a directory"));
}

/// A12 says archives are reproducible. `byte_identical_when_run_twice` below
/// checks that at `-T1`, which is not the configuration anyone gets: `--threads`
/// defaults to 0, and multithreaded zstd partitions the input into jobs, so it
/// is the case where reproducibility could plausibly fail.
///
/// The input is many times zstd's job size so more than one worker takes part.
/// The second assertion is what keeps this test honest — if the fixture ever
/// shrinks below a job, the `-T0` and `-T1` archives become identical and this
/// silently stops testing multithreading at all.
#[test]
fn byte_identical_at_the_default_thread_count() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();

    // ~24 MB of compressible text, generated rather than stored.
    const WORDS: [&str; 8] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
    ];
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut text = String::with_capacity(24 << 20);
    while text.len() < (24 << 20) {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        text.push_str(WORDS[(state >> 33) as usize % WORDS.len()]);
        text.push(if state & 0x40 == 0 { ' ' } else { '\n' });
    }
    fs::write(folder.join("text.txt"), text).unwrap();

    for archive in ["a.tar.zst", "b.tar.zst"] {
        xc().current_dir(dir.path())
            .args(["--zstd", "--level", "1", "folder", archive])
            .assert()
            .success();
    }
    let a = fs::read(dir.path().join("a.tar.zst")).unwrap();
    let b = fs::read(dir.path().join("b.tar.zst")).unwrap();
    assert_eq!(
        a, b,
        "two default-threaded packs of the same tree must agree"
    );

    xc().current_dir(dir.path())
        .args(["--zstd", "--level", "1", "-T1", "folder", "single.tar.zst"])
        .assert()
        .success();
    let single = fs::read(dir.path().join("single.tar.zst")).unwrap();
    assert_ne!(
        a, single,
        "the -T0 and -T1 archives are identical, so this fixture no longer \
         engages multithreading and the assertion above proves nothing"
    );
}

#[test]
fn byte_identical_when_run_twice() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["-T1", "folder", "a.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-T1", "folder", "b.tar.zst"])
        .assert()
        .success();
    let a = fs::read(dir.path().join("a.tar.zst")).unwrap();
    let b = fs::read(dir.path().join("b.tar.zst")).unwrap();
    assert_eq!(a, b);
}

#[test]
fn raw_zst_single_file() {
    if skip_without(&["zstd"]) {
        return;
    }
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("bigfile.bin"), b"not a tar, just bytes").unwrap();
    xc().current_dir(dir.path())
        .args(["--zstd", "-3", "bigfile.bin", "bigfile.bin.zst"])
        .assert()
        .success();
    let decoded = StdCommand::new("zstd")
        .args(["-d", "-c", "bigfile.bin.zst"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(decoded.status.success());
    assert_eq!(decoded.stdout, b"not a tar, just bytes");
}

#[test]
#[cfg(unix)]
fn unreadable_file_fails_closed_unless_partial_is_explicit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("ok.txt"), b"ok").unwrap();
    let secret = folder.join("secret.txt");
    fs::write(&secret, b"nope").unwrap();
    let mut perms = fs::metadata(&secret).unwrap().permissions();
    perms.set_mode(0o000);
    fs::set_permissions(&secret, perms).unwrap();

    let result = xc()
        .current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .output()
        .unwrap();

    assert_ne!(
        result.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !dir.path().join("out.tar.zst").exists(),
        "a default create must not commit a partial archive"
    );

    let result = xc()
        .current_dir(dir.path())
        .args(["--allow-partial", "folder", "out.tar.zst"])
        .output()
        .unwrap();

    // Restore so tempdir can clean up.
    let mut perms = fs::metadata(&secret).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&secret, perms).unwrap();

    assert_eq!(
        result.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let listing = list_tar_zst(dir.path(), "out.tar.zst");
    assert!(listing.contains("ok.txt"), "{listing}");
    assert!(!listing.contains("secret.txt"), "{listing}");
    let report: serde_json::Value = serde_json::from_slice(
        &fs::read(dir.path().join("out.tar.zst.xc-omissions.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["omitted_entries"], 1);
}
