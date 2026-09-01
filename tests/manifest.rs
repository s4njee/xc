use assert_cmd::Command;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

#[test]
fn embedded_manifest_verifies_tar_and_detects_tampering() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::write(dir.path().join("source/file.txt"), b"manifest payload\n").unwrap();
    xc().current_dir(dir.path())
        .args(["--manifest", "source", "archive.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-t", "--json", "archive.tar"])
        .assert()
        .success()
        .stdout("{\"schema_version\":\"xc.manifest.verify.v1\",\"status\":\"ok\",\"content_hash\":\"verified\",\"signature\":\"not_requested\"}\n");

    let mut archive = fs::read(dir.path().join("archive.tar")).unwrap();
    let old = b"manifest payload";
    let new = b"MANIFEST PAYLOAD";
    let offset = archive
        .windows(old.len())
        .position(|window| window == old)
        .unwrap();
    archive[offset..offset + old.len()].copy_from_slice(new);
    fs::write(dir.path().join("archive.tar"), archive).unwrap();
    xc().current_dir(dir.path())
        .args(["-t", "archive.tar"])
        .assert()
        .failure()
        .code(4)
        .stderr(predicates::str::contains("SHA-256 mismatch"));
}

#[cfg(unix)]
#[test]
fn embedded_manifest_verifies_tar_hard_links() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::write(dir.path().join("source/a.txt"), b"shared payload\n").unwrap();
    std::fs::hard_link(
        dir.path().join("source/a.txt"),
        dir.path().join("source/b.txt"),
    )
    .unwrap();
    xc().current_dir(dir.path())
        .args(["--manifest", "source", "archive.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-t", "archive.tar"])
        .assert()
        .success();
}

#[test]
fn embedded_manifest_verifies_zip_and_sevenz() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::write(dir.path().join("source/file.txt"), b"manifest payload\n").unwrap();
    for archive in ["archive.zip", "archive.7z"] {
        xc().current_dir(dir.path())
            .args(["--manifest", "source", archive])
            .assert()
            .success();
        xc().current_dir(dir.path())
            .args(["-t", "--json", archive])
            .assert()
            .success()
            .stdout("{\"schema_version\":\"xc.manifest.verify.v1\",\"status\":\"ok\",\"content_hash\":\"verified\",\"signature\":\"not_requested\"}\n");
    }
}

#[test]
fn minisign_manifest_is_embedded_and_required_verification_is_explicit() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::write(dir.path().join("source/file.txt"), b"signed payload\n").unwrap();
    let keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    fs::write(
        dir.path().join("key.pub"),
        keys.pk.to_box().unwrap().to_bytes(),
    )
    .unwrap();
    fs::write(
        dir.path().join("key.sec"),
        keys.sk.to_box(None).unwrap().to_bytes(),
    )
    .unwrap();

    for archive in ["archive.tar", "archive.zip", "archive.7z"] {
        xc().current_dir(dir.path())
            .args([
                "--manifest",
                "--manifest-signing-key",
                "key.sec",
                "source",
                archive,
            ])
            .assert()
            .success();
        xc().current_dir(dir.path())
            .args([
                "-t",
                "--require-signature",
                "--manifest-public-key",
                "key.pub",
                archive,
            ])
            .assert()
            .success();
    }
    xc().current_dir(dir.path())
        .args([
            "-x",
            "--require-signature",
            "--manifest-public-key",
            "key.pub",
            "archive.tar",
            "restore",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/source/file.txt")).unwrap(),
        b"signed payload\n"
    );
    let mut archive = fs::read(dir.path().join("archive.tar")).unwrap();
    let old = b"signed payload";
    let new = b"SIGNED PAYLOAD";
    let offset = archive
        .windows(old.len())
        .position(|window| window == old)
        .unwrap();
    archive[offset..offset + old.len()].copy_from_slice(new);
    fs::write(dir.path().join("archive.tar"), archive).unwrap();
    xc().current_dir(dir.path())
        .args([
            "-x",
            "--require-signature",
            "--manifest-public-key",
            "key.pub",
            "archive.tar",
            "bad-restore",
        ])
        .assert()
        .failure()
        .code(4);
    assert!(!dir.path().join("bad-restore").exists());
}

#[test]
fn manifest_rejects_reserved_source_path() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join(".xc")).unwrap();
    fs::write(dir.path().join(".xc/manifest.v1"), b"user data").unwrap();
    xc().current_dir(dir.path())
        .args(["--manifest", ".xc", "archive.tar"])
        .assert()
        .failure()
        .code(1)
        .stderr(predicates::str::contains("reserved"));
}
