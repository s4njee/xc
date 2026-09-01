use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn sevenzz() -> Option<&'static str> {
    ["7zz", "7z"].into_iter().find(|bin| {
        StdCommand::new(bin)
            .arg("i")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

fn seed_folder(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hello 7z\n").unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

#[test]
fn round_trip_7z() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--7z", "-3", "-T1", "folder", "out.7z"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-l", "out.7z"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));

    xc().current_dir(dir.path())
        .args(["-t", "out.7z"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-x", "out.7z", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );
    assert_eq!(
        fs::read(dir.path().join("restore/folder/sub/nested.txt")).unwrap(),
        b"nested\n"
    );
}

#[test]
fn sevenz_round_trips_high_precision_mtime() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let input = folder.join("dated.txt");
    fs::write(&input, b"dated\n").unwrap();
    let expected = SystemTime::UNIX_EPOCH
        + Duration::from_secs(1_700_000_000)
        + Duration::from_nanos(123_456_700);
    fs::File::open(&input)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(expected))
        .unwrap();

    xc().current_dir(dir.path())
        .args(["--7z", "-T1", "folder", "out.7z"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "out.7z", "restore"])
        .assert()
        .success();

    let restored = fs::metadata(dir.path().join("restore/folder/dated.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(restored, expected);
}

#[test]
fn infer_7z_from_extension() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.7z"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-l", "out.7z"])
        .assert()
        .success()
        .stdout(contains("nested.txt"));
}

#[test]
fn xc_archive_opens_with_7zz() {
    let Some(bin) = sevenzz() else {
        eprintln!("skipping: no 7zz/7z on PATH");
        return;
    };
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--7z", "-1", "-T1", "folder", "out.7z"])
        .assert()
        .success();

    let listed = StdCommand::new(bin)
        .args(["l", "-bd", "out.7z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listing = String::from_utf8_lossy(&listed.stdout);
    assert!(listing.contains("hello.txt"), "{listing}");

    let extracted = StdCommand::new(bin)
        .args(["x", "-y", "-bd", "-orestore_sys", "out.7z"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(extracted.success());
    assert_eq!(
        fs::read(dir.path().join("restore_sys/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );
}

#[test]
fn system_7zz_archive_opens_with_xc() {
    let Some(bin) = sevenzz() else {
        eprintln!("skipping: no 7zz/7z on PATH");
        return;
    };
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let status = StdCommand::new(bin)
        .args(["a", "-bd", "-mx=1", "sys.7z", "folder"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    xc().current_dir(dir.path())
        .args(["-l", "sys.7z"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));

    xc().current_dir(dir.path())
        .args(["-x", "sys.7z", "fromsys"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("fromsys/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );
}

#[test]
fn sevenz_extract_keeps_existing_paths_by_default() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--7z", "folder", "out.7z"])
        .assert()
        .success();

    let existing = dir.path().join("restore/folder/hello.txt");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, b"local copy").unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "out.7z", "restore"])
        .assert()
        .code(2)
        .stderr(contains("existing file kept"));
    assert_eq!(fs::read(&existing).unwrap(), b"local copy");

    xc().current_dir(dir.path())
        .args(["-x", "--overwrite", "out.7z", "restore"])
        .assert()
        .success();
    assert_eq!(fs::read(&existing).unwrap(), b"hello 7z\n");
}

#[test]
fn encrypted_7z_uses_secret_sources_and_hides_header_names() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let password_file = dir.path().join("password.txt");
    fs::write(&password_file, b"secret-7z\n").unwrap();

    xc().current_dir(dir.path())
        .args([
            "--7z",
            "--password-file",
            password_file.to_str().unwrap(),
            "folder",
            "secret.7z",
        ])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-l", "secret.7z"])
        .assert()
        .code(1)
        .stderr(contains("password required"));
    xc().current_dir(dir.path())
        .env("XC_7Z_PASSWORD", "wrong")
        .args(["-t", "--password-env", "XC_7Z_PASSWORD", "secret.7z"])
        .assert()
        .code(1)
        .stderr(contains("invalid archive password"));
    xc().current_dir(dir.path())
        .args([
            "-x",
            "--password-file",
            password_file.to_str().unwrap(),
            "secret.7z",
            "restore",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );

    let Some(bin) = sevenzz() else {
        return;
    };
    let system_test = StdCommand::new(bin)
        .args(["t", "-bd", "-psecret-7z", "secret.7z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        system_test.status.success(),
        "{}",
        String::from_utf8_lossy(&system_test.stderr)
    );
}

/// Regression: the 7z coder chain must compress before it encrypts.
///
/// `ArchiveWriter::create_writer` wraps the method list starting at the output
/// stream, so the *last* entry is the coder that sees raw member bytes. With
/// AES appended after LZMA2, LZMA2 was handed ciphertext -- incompressible by
/// construction -- and encrypted archives came out at roughly the size of their
/// input, ~16x their plain equivalents. The chain still declared `LZMA2 7zAES`
/// and still round-tripped, so only the output size catches this.
#[test]
fn encrypted_7z_compresses_like_plain_7z() {
    // Deterministic, compressible but not degenerately so: a fixed word list
    // drawn by an LCG, which LZMA2 shrinks hard and AES does not shrink at all.
    const WORDS: [&str; 8] = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
    ];
    const MEMBER_BYTES: usize = 256 * 1024;

    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();

    let mut state = 0x243f_6a88_85a3_08d3_u64;
    let mut raw_bytes = 0usize;
    for i in 0..8 {
        let mut body = String::with_capacity(MEMBER_BYTES + 16);
        while body.len() < MEMBER_BYTES {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            body.push_str(WORDS[(state >> 33) as usize % WORDS.len()]);
            body.push(' ');
        }
        raw_bytes += body.len();
        fs::write(tree.join(format!("member{i}.txt")), body).unwrap();
    }

    let password_file = dir.path().join("password.txt");
    fs::write(&password_file, b"secret-7z\n").unwrap();

    // Both the serial and the pooled writer paths build the chain themselves.
    for threads in ["1", "4"] {
        let plain = format!("plain-{threads}.7z");
        let encrypted = format!("encrypted-{threads}.7z");

        xc().current_dir(dir.path())
            .args(["--7z", &format!("-T{threads}"), "tree", &plain])
            .assert()
            .success();
        xc().current_dir(dir.path())
            .args([
                "--7z",
                &format!("-T{threads}"),
                "--password-file",
                password_file.to_str().unwrap(),
                "tree",
                &encrypted,
            ])
            .assert()
            .success();

        let plain_len = fs::metadata(dir.path().join(&plain)).unwrap().len();
        let encrypted_len = fs::metadata(dir.path().join(&encrypted)).unwrap().len();

        // Encryption costs a salt, an IV and block padding per stream -- a few
        // dozen bytes per member, not a multiple of the archive.
        assert!(
            encrypted_len < plain_len * 2,
            "-T{threads}: encrypted 7z is {encrypted_len} bytes vs {plain_len} plain; \
             encryption should not defeat compression"
        );
        // Independent of the plain baseline: the payload must actually shrink.
        assert!(
            (encrypted_len as usize) * 4 < raw_bytes,
            "-T{threads}: encrypted 7z is {encrypted_len} bytes for {raw_bytes} bytes of \
             compressible input; LZMA2 is not seeing plaintext"
        );

        // A smaller archive is only a fix if it still decodes.
        let restore = format!("restore-{threads}");
        xc().current_dir(dir.path())
            .args([
                "-x",
                "--password-file",
                password_file.to_str().unwrap(),
                &encrypted,
                &restore,
            ])
            .assert()
            .success();
        for i in 0..8 {
            let name = format!("member{i}.txt");
            assert_eq!(
                fs::read(dir.path().join(&restore).join("tree").join(&name)).unwrap(),
                fs::read(tree.join(&name)).unwrap(),
                "-T{threads}: {name} did not round-trip"
            );
        }
    }
}
