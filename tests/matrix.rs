//! v1 stream matrix: tar, tar.zst, tar.gz, tar.xz, raw zst/gz/xz.

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed_folder(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hello matrix\n").unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

fn round_trip(create_args: &[&str], archive: &str) {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let mut args: Vec<&str> = create_args.to_vec();
    args.push("folder");
    args.push(archive);
    xc().current_dir(dir.path()).args(&args).assert().success();

    xc().current_dir(dir.path())
        .args(["-l", archive])
        .assert()
        .success()
        .stdout(contains("hello.txt"));

    xc().current_dir(dir.path())
        .args(["-x", archive, "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hello matrix\n"
    );
    assert_eq!(
        fs::read(dir.path().join("restore/folder/sub/nested.txt")).unwrap(),
        b"nested\n"
    );
}

fn raw_round_trip(flag: &str, dest: &str, extracted: &str) {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("blob.bin"), b"raw payload").unwrap();
    xc().current_dir(dir.path())
        .args([flag, "-3", "blob.bin", dest])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", dest, "out"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out").join(extracted)).unwrap(),
        b"raw payload"
    );
}

#[test]
fn tar_uncompressed() {
    round_trip(&["--tar"], "out.tar");
}

#[test]
fn tar_zst() {
    round_trip(&["--zstd", "-3", "-T1"], "out.tar.zst");
}

#[test]
fn tar_gz() {
    round_trip(&["--gzip", "-3"], "out.tar.gz");
}

#[test]
fn tar_xz() {
    round_trip(&["--xz", "-1", "-T1"], "out.tar.xz");
}

#[test]
fn infer_tar_gz_from_extension() {
    round_trip(&[], "out.tar.gz");
}

/// `--threads N` used to be refused for xz with a message claiming the format
/// "supports one encoder thread", while `--threads 0` slipped past the `> 1`
/// test and produced a genuinely multithreaded archive. Pin that an explicit
/// count is accepted on both surfaces and round-trips, and that gzip and
/// bzip2 -- which really do have one encoder thread here -- are still refused.
///
/// The refusal is only checked on `pack`: the classic surface never had this
/// guard and accepts `-T4` for gzip and bzip2 silently. That divergence is
/// recorded in SHIP-BACKLOG.md rather than changed here.
#[test]
fn xz_accepts_an_explicit_thread_count_but_gzip_and_bzip2_do_not() {
    round_trip(&["--xz", "-1", "-T4"], "out.tar.xz");

    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args([
            "pack",
            "folder",
            "packed.tar.xz",
            "--format",
            "tar.xz",
            "--level",
            "1",
            "--threads",
            "4",
        ])
        .assert()
        .success();

    for (archive, format) in [("g.tar.gz", "tar.gz"), ("b.tar.bz2", "tar.bz2")] {
        xc().current_dir(dir.path())
            .args([
                "pack",
                "folder",
                archive,
                "--format",
                format,
                "--level",
                "1",
                "--threads",
                "4",
            ])
            .assert()
            .failure()
            .stderr(contains("supports one encoder thread"));
    }
}

/// `XC_XZ_BLOCK_SIZE` is the knob that trades compression for parallelism in
/// multithreaded xz, so prove it reaches the encoder rather than being read
/// and dropped. Small blocks restart the dictionary more often, which on
/// repetitive input must produce a measurably larger archive.
#[test]
fn xz_block_size_env_changes_the_archive() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    // Repetitive across megabytes, so matches that cross a block boundary are
    // exactly what gets lost.
    let unit = b"the quick brown fox jumps over the lazy dog 0123456789
";
    let mut payload = Vec::with_capacity(12 << 20);
    while payload.len() < (12 << 20) {
        payload.extend_from_slice(unit);
    }
    fs::write(folder.join("repeat.txt"), &payload).unwrap();

    let mut sizes = Vec::new();
    for (block, archive) in [("1M", "small-blocks.tar.xz"), ("64M", "one-block.tar.xz")] {
        xc().current_dir(dir.path())
            .env("XC_XZ_BLOCK_SIZE", block)
            .args(["--xz", "-1", "-T4", "folder", archive])
            .assert()
            .success();
        sizes.push(fs::metadata(dir.path().join(archive)).unwrap().len());
        // Whatever the block size, the archive still reads back.
        xc().current_dir(dir.path())
            .args(["-x", archive, &format!("out-{block}")])
            .assert()
            .success();
        assert_eq!(
            fs::read(dir.path().join(format!("out-{block}/folder/repeat.txt"))).unwrap(),
            payload,
            "{block} blocks round-tripped"
        );
    }
    assert!(
        sizes[0] > sizes[1],
        "1 MiB blocks ({}) should compress worse than one 64 MiB block ({})",
        sizes[0],
        sizes[1]
    );
}

/// Deterministic, genuinely compressible text: repeated vocabulary in a
/// pseudo-random order, so there is long-range redundancy for a high level to
/// find but not so much that every level collapses to the same size.
fn compressible_tree(dir: &Path) {
    const WORDS: [&str; 8] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
    ];
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut text = String::with_capacity(560_000);
    for line in 0..8_000 {
        for word in 0..12 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            if word > 0 {
                text.push(' ');
            }
            text.push_str(WORDS[(state >> 33) as usize % WORDS.len()]);
        }
        if line + 1 < 8_000 {
            text.push('\n');
        }
    }
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("text.txt"), text).unwrap();
}

fn pack_at(dir: &Path, archive: &str, args: &[&str]) -> u64 {
    let mut full: Vec<&str> = args.to_vec();
    full.push("folder");
    full.push(archive);
    xc().current_dir(dir).args(&full).assert().success();
    fs::metadata(dir.join(archive)).unwrap().len()
}

/// zstd level 19 is a boundary worth pinning from both sides: it is the
/// highest level that does *not* require `--ultra`, and it is what
/// `--profile small` resolves to, so it is the level a shipped default
/// actually encodes at.
///
/// Nothing previously encoded anything at 19 — the existing coverage asserts
/// the number appears in `--explain` and `--dry-run` output, which would still
/// pass if the level never reached the encoder.
#[test]
fn zstd_level_19_is_the_last_level_before_ultra_and_reaches_the_encoder() {
    let dir = tempdir().unwrap();
    compressible_tree(dir.path());

    // 19 is accepted bare; 20 is not. Both sides of the edge.
    let low = pack_at(dir.path(), "l3.tar.zst", &["--zstd", "--level", "3"]);
    let high = pack_at(dir.path(), "l19.tar.zst", &["--zstd", "--level", "19"]);
    xc().current_dir(dir.path())
        .args(["--zstd", "--level", "20", "folder", "l20.tar.zst"])
        .assert()
        .failure()
        .stderr(contains("--ultra"));
    // …and 19 is still valid when `--ultra` raises the ceiling to 22.
    let ultra19 = pack_at(
        dir.path(),
        "u19.tar.zst",
        &["--zstd", "--ultra", "--level", "19"],
    );

    // The level reaches the encoder rather than being parsed and dropped: on
    // this input 19 is about 40% smaller than 3.
    assert!(
        high < low,
        "level 19 ({high}) should compress better than level 3 ({low})"
    );
    assert_eq!(
        high, ultra19,
        "--ultra must not change what level 19 encodes"
    );

    // And the archive it produces is a real archive.
    xc().current_dir(dir.path())
        .args(["-x", "l19.tar.zst", "out"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out/folder/text.txt")).unwrap(),
        fs::read(dir.path().join("folder/text.txt")).unwrap(),
        "level 19 round-trips byte-exactly"
    );
}

/// `--profile small` ships level 19, so the profile's own path has to encode
/// and read back, not just resolve.
#[test]
fn small_profile_packs_and_reads_back_at_level_19() {
    let dir = tempdir().unwrap();
    compressible_tree(dir.path());

    // The profile resolves to 19 …
    xc().current_dir(dir.path())
        .args([
            "pack",
            "folder",
            "x.tar.zst",
            "--profile",
            "small",
            "--explain",
            "--dry-run",
        ])
        .assert()
        .success()
        .stderr(contains("resolved: format tar.zst, level 19"));

    // … and encodes at it. The size equality is the load-bearing assertion:
    // the `--explain` line above would still print if the level never reached
    // the encoder.
    xc().current_dir(dir.path())
        .args(["pack", "folder", "small.tar.zst", "--profile", "small"])
        .assert()
        .success();

    let explicit = pack_at(dir.path(), "explicit.tar.zst", &["--zstd", "--level", "19"]);
    let profile = fs::metadata(dir.path().join("small.tar.zst"))
        .unwrap()
        .len();
    assert_eq!(
        profile, explicit,
        "--profile small should encode exactly as --level 19 does"
    );

    xc().current_dir(dir.path())
        .args(["unpack", "small.tar.zst", "--output", "restored"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restored/folder/text.txt")).unwrap(),
        fs::read(dir.path().join("folder/text.txt")).unwrap()
    );
}

#[test]
fn infer_tar_xz_from_extension() {
    round_trip(&["-1"], "out.tar.xz");
}

#[test]
fn infer_tar_from_extension() {
    round_trip(&[], "out.tar");
}

#[test]
fn raw_zst() {
    raw_round_trip("--zstd", "blob.bin.zst", "blob.bin");
}

#[test]
fn raw_gz() {
    raw_round_trip("--gzip", "blob.bin.gz", "blob.bin");
}

#[test]
fn raw_xz() {
    raw_round_trip("--xz", "blob.bin.xz", "blob.bin");
}

#[test]
fn gzip_threads_note_under_verbose() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["-v", "--gzip", "-T0", "folder", "out.tar.gz"])
        .assert()
        .success()
        .stderr(contains("gzip is single-threaded"));
}

#[test]
fn gzip_interop_system_tools() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--gzip", "-3", "folder", "out.tar.gz"])
        .assert()
        .success();
    let mut gzip = StdCommand::new("gzip")
        .args(["-dc", "out.tar.gz"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let tar = StdCommand::new("tar")
        .args(["tf", "-"])
        .stdin(gzip.stdout.take().unwrap())
        .output()
        .unwrap();
    gzip.wait().unwrap();
    assert!(
        tar.status.success(),
        "{}",
        String::from_utf8_lossy(&tar.stderr)
    );
    let listing = String::from_utf8_lossy(&tar.stdout);
    assert!(listing.contains("hello.txt"), "{listing}");
}

#[test]
fn xz_interop_system_tools() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--xz", "-1", "folder", "out.tar.xz"])
        .assert()
        .success();
    let mut xz = StdCommand::new("xz")
        .args(["-dc", "out.tar.xz"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let tar = StdCommand::new("tar")
        .args(["tf", "-"])
        .stdin(xz.stdout.take().unwrap())
        .output()
        .unwrap();
    xz.wait().unwrap();
    assert!(
        tar.status.success(),
        "{}",
        String::from_utf8_lossy(&tar.stderr)
    );
    let listing = String::from_utf8_lossy(&tar.stdout);
    assert!(listing.contains("hello.txt"), "{listing}");
}

#[test]
fn system_gzip_tar_opens_with_xc() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let status = StdCommand::new("sh")
        .args(["-c", "tar cf - folder | gzip -c > sys.tar.gz"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    xc().current_dir(dir.path())
        .args(["-l", "sys.tar.gz"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));
}

#[test]
fn tgz_extension() {
    round_trip(&[], "out.tgz");
}
