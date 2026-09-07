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
/// S25/U18: the refusal now lives on the one resolution path both surfaces
/// share, so the classic spellings refuse exactly like the job surface.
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

    // The same guard through the classic spellings: `--gzip -T4` refuses
    // rather than silently ignoring the count (S25).
    for args in [
        vec!["--gzip", "-T4", "folder", "c.tar.gz"],
        vec!["--gzip", "--threads", "4", "folder", "c2.tar.gz"],
        vec!["--bzip2", "--threads", "4", "folder", "c3.tar.bz2"],
    ] {
        xc().current_dir(dir.path())
            .args(&args)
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

/// The full level matrix: zstd 1/11/19/22 and xz 1/3/5/9, each xz level with
/// and without `-e`.
///
/// Every combination must round-trip byte-exactly, and the level must reach the
/// encoder rather than being parsed and dropped — checked by comparing sizes
/// rather than by reading `--explain`.
///
/// `--ultra` (zstd 20–22) and `-e` (xz extreme) live only on the classic
/// surface, so the matrix uses it throughout. See
/// `high_effort_flags_are_classic_surface_only`.
#[test]
fn level_matrix_round_trips_and_the_level_reaches_the_encoder() {
    let dir = tempdir().unwrap();
    compressible_tree(dir.path());
    let original = fs::read(dir.path().join("folder/text.txt")).unwrap();

    let mut zstd_sizes = Vec::new();
    for level in ["1", "11", "19", "22"] {
        let archive = format!("z{level}.tar.zst");
        let mut args = vec!["--zstd", "--level", level];
        if level == "22" {
            args.push("--ultra");
        }
        zstd_sizes.push((level, pack_at(dir.path(), &archive, &args)));
        xc().current_dir(dir.path())
            .args(["-x", &archive, &format!("out-z{level}")])
            .assert()
            .success();
        assert_eq!(
            fs::read(dir.path().join(format!("out-z{level}/folder/text.txt"))).unwrap(),
            original,
            "zstd -{level} round-trips"
        );
    }

    let mut xz_sizes = Vec::new();
    for level in ["1", "3", "5", "9"] {
        for extreme in [false, true] {
            let tag = if extreme {
                format!("{level}e")
            } else {
                level.to_string()
            };
            let archive = format!("x{tag}.tar.xz");
            let mut args = vec!["--xz", "--level", level];
            if extreme {
                args.push("-e");
            }
            xz_sizes.push((tag.clone(), pack_at(dir.path(), &archive, &args)));
            xc().current_dir(dir.path())
                .args(["-x", &archive, &format!("out-x{tag}")])
                .assert()
                .success();
            assert_eq!(
                fs::read(dir.path().join(format!("out-x{tag}/folder/text.txt"))).unwrap(),
                original,
                "xz -{tag} round-trips"
            );
        }
    }

    // Within a codec, a higher level produces a smaller archive -- but only
    // where the levels are actually distinguishable on an input this size.
    //
    // zstd 19 and 22 are not. They land within a byte or two of each other on
    // 550 KB, and which way round they fall moves with the fixture's mtimes,
    // which differ on every run. Asserting an ordering there was reading noise:
    // it passed about half the time. Level 22 does earn its keep on real input
    // -- 825,108,916 -> 815,891,268 bytes, 1.1%, on the 1.1 GB `models` corpus
    // in BENCHMARKSv2.md -- but proving that here would mean a fixture large
    // enough to take minutes to compress.
    for pair in zstd_sizes[..3].windows(2) {
        let ((lo, lo_size), (hi, hi_size)) = (&pair[0], &pair[1]);
        assert!(
            hi_size < lo_size,
            "zstd -{hi} ({hi_size}) should be smaller than -{lo} ({lo_size})"
        );
    }
    let (nineteen, twentytwo) = (zstd_sizes[2].1, zstd_sizes[3].1);
    let spread = nineteen.abs_diff(twentytwo);
    assert!(
        spread * 100 < nineteen,
        "zstd -19 ({nineteen}) and -22 ({twentytwo}) should be within 1% at this \
         input size; a real difference here means the fixture changed and the \
         comparison above is worth revisiting"
    );
    let plain: Vec<_> = xz_sizes.iter().filter(|(t, _)| !t.ends_with('e')).collect();
    for pair in plain.windows(2) {
        let ((lo, lo_size), (hi, hi_size)) = (pair[0], pair[1]);
        assert!(
            hi_size <= lo_size,
            "xz -{hi} ({hi_size}) should not be larger than -{lo} ({lo_size})"
        );
    }

    // The top level is meaningfully better than the bottom, so the assertions
    // above are not comparing a column of identical numbers.
    assert!(
        zstd_sizes[3].1 * 10 < zstd_sizes[0].1 * 7,
        "zstd -22 should be well under -1: {zstd_sizes:?}"
    );
    assert!(
        plain[3].1 * 10 < plain[0].1 * 7,
        "xz -9 should be well under -1: {plain:?}"
    );

    // `-e` reaches the encoder: it changes the output at every level.
    for level in ["1", "3", "5", "9"] {
        let plain = xz_sizes.iter().find(|(t, _)| t == level).unwrap().1;
        let extreme = xz_sizes
            .iter()
            .find(|(t, _)| t == &format!("{level}e"))
            .unwrap()
            .1;
        assert_ne!(plain, extreme, "xz -{level}e should differ from -{level}");
    }
}

/// `-e` is *not* uniformly smaller, and that is xz's behaviour rather than a
/// bug in `xc` — the system `xz` binary reproduces it byte for byte on the same
/// input. At preset 9 on data smaller than the dictionary, extreme mode is
/// **larger** than plain: on this fixture 9e loses to 9, while 1e and 3e win
/// enormously.
///
/// Pinned so nobody "fixes" it into a monotonicity assertion that is false.
#[test]
fn xz_extreme_is_not_uniformly_smaller() {
    let dir = tempdir().unwrap();
    compressible_tree(dir.path());

    let nine = pack_at(dir.path(), "n9.tar.xz", &["--xz", "--level", "9"]);
    let nine_e = pack_at(dir.path(), "n9e.tar.xz", &["--xz", "--level", "9", "-e"]);
    let one = pack_at(dir.path(), "n1.tar.xz", &["--xz", "--level", "1"]);
    let one_e = pack_at(dir.path(), "n1e.tar.xz", &["--xz", "--level", "1", "-e"]);

    assert!(
        one_e < one,
        "at preset 1, extreme helps a great deal: {one_e} vs {one}"
    );
    assert!(
        nine_e > nine,
        "at preset 9 on an input this size, extreme costs bytes: {nine_e} vs {nine}. \
         `xz -9e` does the same. If this ever fails, check the system tool before \
         changing the assertion."
    );
}

/// `--ultra` and `-e` exist only on the classic surface, so `xc pack` cannot
/// reach zstd 20–22 or xz extreme at all.
///
/// Recorded rather than fixed: it is the same split S25 describes for
/// `--threads`, and closing it is that story's job.
#[test]
fn high_effort_flags_are_classic_surface_only() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());

    for flag in ["--ultra", "-e"] {
        xc().current_dir(dir.path())
            .args(["pack", "folder", "o.tar.zst", flag])
            .assert()
            .failure()
            .stderr(contains("unexpected argument"));
    }

    // So the highest level `pack` can reach for zstd is 19: 22 needs a flag it
    // does not have.
    xc().current_dir(dir.path())
        .args([
            "pack",
            "folder",
            "o.tar.zst",
            "--format",
            "tar.zst",
            "--level",
            "22",
        ])
        .assert()
        .failure()
        .stderr(contains("--ultra"));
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

#[test]
fn gzip_interop_system_tools() {
    if skip_without(&["gzip", "tar"]) {
        return;
    }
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
    if skip_without(&["xz", "tar"]) {
        return;
    }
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

/// Drives a POSIX shell pipeline, so unix only. `gzip_interop_system_tools`
/// covers the same agreement in the other direction without a shell.
#[cfg(unix)]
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
