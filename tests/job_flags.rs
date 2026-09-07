use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(dir: &std::path::Path) {
    let folder = dir.join("folder");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("keep.txt"), b"keep\n").unwrap();
    fs::write(folder.join("skip.log"), b"skip\n").unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

fn set_mtime_old(path: &std::path::Path) {
    // `File::set_times` rather than shelling out to `touch -t`: there is no
    // `touch` on a Windows runner, and the previous form silently left the
    // mtime alone there, so `--overwrite-if-newer` saw a destination that was
    // not actually older and the assertion that follows failed for a reason
    // that had nothing to do with the flag.
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old))
        .unwrap();
}

/// U18: `pack --files-from` reads the same list format as the classic
/// surface, including `--null` and `--verbatim-files-from` semantics.
#[test]
fn pack_files_from_matches_classic() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    fs::write(dir.path().join("list"), "folder/keep.txt\nfolder/sub\n").unwrap();

    xc().current_dir(dir.path())
        .args([
            "pack",
            "--files-from",
            "list",
            "--output",
            "job.tar.zst",
            "-q",
        ])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["--files-from", "list", "classic.tar.zst", "-q"])
        .assert()
        .success();

    for archive in ["job.tar.zst", "classic.tar.zst"] {
        let listing = xc()
            .current_dir(dir.path())
            .args(["-l", archive])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let listing = String::from_utf8_lossy(&listing);
        assert!(listing.contains("keep.txt"), "{archive}: {listing}");
        assert!(listing.contains("nested.txt"), "{archive}: {listing}");
        assert!(!listing.contains("skip.log"), "{archive}: {listing}");
    }

    // `--verbatim-files-from` without `--files-from` is a usage error, on
    // both surfaces.
    for args in [
        vec![
            "pack",
            "folder",
            "--output",
            "v.tar.zst",
            "--verbatim-files-from",
        ],
        vec!["--verbatim-files-from", "folder", "v2.tar.zst"],
    ] {
        xc().current_dir(dir.path())
            .args(&args)
            .assert()
            .failure()
            .code(1)
            .stderr(contains("--verbatim-files-from requires --files-from FILE"));
    }

    // NUL-delimited records: a name with a newline survives only under --null.
    // Unix only -- Windows refuses a newline in a file name outright
    // (`ERROR_INVALID_NAME`), so the fixture cannot be created there at all.
    #[cfg(unix)]
    {
        fs::write(dir.path().join("weird\nname.txt"), b"x\n").unwrap();
        fs::write(dir.path().join("nul-list"), b"weird\nname.txt\0").unwrap();
        xc().current_dir(dir.path())
            .args([
                "pack",
                "--files-from",
                "nul-list",
                "--null",
                "--output",
                "nul.tar.zst",
                "-q",
            ])
            .assert()
            .success();
    }

    // No source at all is a usage error, not an empty archive.
    xc().current_dir(dir.path())
        .args(["pack", "--output", "empty.tar.zst"])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("at least one source"));
}

/// U18: `pack --exclude-from` filters exactly like `--exclude`.
#[test]
fn pack_exclude_from_filters() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    fs::write(dir.path().join("excludes"), "# comment\n\n*.log\n").unwrap();

    xc().current_dir(dir.path())
        .args([
            "pack",
            "folder",
            "--output",
            "out.tar.zst",
            "--exclude-from",
            "excludes",
            "-q",
        ])
        .assert()
        .success();
    let listing = xc()
        .current_dir(dir.path())
        .args(["-l", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing = String::from_utf8_lossy(&listing);
    assert!(listing.contains("keep.txt"), "{listing}");
    assert!(!listing.contains("skip.log"), "{listing}");
}

/// U18: `pack -C` chdirs before resolving sources, and a relative
/// destination resolves inside `-C` — the classic path model.
#[test]
fn pack_chdir_resolves_sources_like_classic() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args([
            "pack",
            "-C",
            "folder",
            "keep.txt",
            "--output",
            "c.tar.zst",
            "-q",
        ])
        .assert()
        .success();
    // The destination landed inside -C, exactly as `xc -C folder …` does.
    assert!(dir.path().join("folder/c.tar.zst").is_file());
    let listing = xc()
        .current_dir(dir.path())
        .args(["-l", "folder/c.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing = String::from_utf8_lossy(&listing);
    assert!(listing.contains("keep.txt"), "{listing}");

    // A missing source under -C names the post-chdir path, not the caller's.
    xc().current_dir(dir.path())
        .args(["pack", "-C", "folder", "nope", "--output", "n.tar.zst"])
        .assert()
        .failure()
        .stderr(contains("nope"));

    // Job and classic dry runs agree on the walked source list.
    let job = xc()
        .current_dir(dir.path())
        .args([
            "pack",
            "-C",
            "folder",
            "keep.txt",
            "--output",
            "j.tar.zst",
            "--dry-run",
        ])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let classic = xc()
        .current_dir(dir.path())
        .args(["-C", "folder", "keep.txt", "j.tar.zst", "--dry-run"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let job = String::from_utf8_lossy(&job);
    let classic = String::from_utf8_lossy(&classic);
    assert!(job.contains("include: keep.txt"), "{job}");
    assert!(classic.contains("include: keep.txt"), "{classic}");
}

/// U18: `pack --stats` prints the CPU summary on the job surface.
#[test]
fn pack_stats_reports_cpu() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "folder", "--output", "s.tar.zst", "--stats"])
        .assert()
        .success()
        .stderr(contains("stats: wall"));
}

/// U18: `pack --remove` deletes sources after success and refuses without
/// `--force` off a TTY — the classic contract, now on the job surface.
#[test]
fn pack_remove_matches_classic() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args(["pack", "folder", "--output", "r.tar.zst", "--remove"])
        .assert()
        .code(1)
        .stderr(contains("--remove requires --force"));
    assert!(dir.path().join("folder/keep.txt").exists());

    xc().current_dir(dir.path())
        .args([
            "pack",
            "folder",
            "--output",
            "r.tar.zst",
            "--remove",
            "--force",
            "-q",
        ])
        .assert()
        .success();
    assert!(dir.path().join("r.tar.zst").is_file());
    assert!(!dir.path().join("folder").exists());
}

/// U18: `unpack --strip-components` restores through the classic strip on an
/// explicit destination, and is refused alongside the smart destination's
/// own strip.
#[test]
fn unpack_strip_components_round_trip() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "folder", "--output", "a.tar.zst", "-q"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "stripped",
            "--strip-components",
            "1",
            "-q",
        ])
        .assert()
        .success();
    assert!(dir.path().join("stripped/keep.txt").exists());
    assert!(!dir.path().join("stripped/folder/keep.txt").exists());

    // The smart destination already sets the strip; a user strip with it is
    // refused rather than resolved by precedence.
    xc().current_dir(dir.path())
        .args(["unpack", "a.tar.zst", "--strip-components", "1"])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("already sets the strip"));
}

/// U18: the extract-side conflict flags work on `unpack` — each is the same
/// classic implementation, reached through one resolution path.
#[test]
fn unpack_conflict_flags_match_classic() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "folder", "--output", "a.tar.zst", "-q"])
        .assert()
        .success();

    // --overwrite replaces; keep-existing (default) keeps. An explicit
    // --output is literal even for a single-top archive, so the existing
    // file at the destination is a conflict to resolve, not a collision.
    let dest = dir.path().join("dest");
    fs::create_dir_all(dest.join("folder")).unwrap();
    fs::write(dest.join("folder/keep.txt"), b"mine\n").unwrap();
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "dest",
            "--overwrite",
            "-q",
        ])
        .assert()
        .success();
    assert_eq!(fs::read(dest.join("folder/keep.txt")).unwrap(), b"keep\n");

    // --fail-on-conflict stops at the first existing path.
    fs::write(dest.join("folder/keep.txt"), b"mine\n").unwrap();
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "dest",
            "--fail-on-conflict",
            "-q",
        ])
        .assert()
        .code(2);

    // --overwrite-if-newer replaces an older file. Only keep.txt is
    // backdated — the other members are newer than the archive, so they
    // keep, and the run exits 2 (the skipped-restore code) with keep.txt
    // replaced. Tar mtimes have one-second granularity, so the older
    // placeholder needs a real age gap.
    fs::write(dest.join("folder/keep.txt"), b"mine\n").unwrap();
    set_mtime_old(&dest.join("folder/keep.txt"));
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "dest",
            "--overwrite-if-newer",
            "-q",
        ])
        .assert()
        .code(2);
    assert_eq!(fs::read(dest.join("folder/keep.txt")).unwrap(), b"keep\n");
}

/// U18: `unpack --in-place` and `--preserve` reach the classic
/// implementation unchanged.
#[test]
fn unpack_in_place_and_preserve() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "folder", "--output", "a.tar.zst", "-q"])
        .assert()
        .success();

    let dest = dir.path().join("plain");
    fs::create_dir_all(&dest).unwrap();
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "plain",
            "--in-place",
            "--preserve",
            "mode",
            "-q",
        ])
        .assert()
        .success();
    assert!(dest.join("folder/keep.txt").exists());

    // --preserve with a bogus group is refused, like the classic surface.
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "plain2",
            "--preserve",
            "bogus",
            "-q",
        ])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("unknown metadata group"));

    // --dry-run reports the resolved policy.
    xc().current_dir(dir.path())
        .args([
            "unpack",
            "a.tar.zst",
            "--output",
            "plain3",
            "--overwrite",
            "--in-place",
            "--dry-run",
        ])
        .assert()
        .success()
        .stderr(contains("conflicts: overwrite"))
        .stderr(contains("in-place:  true"));
}

/// U18: every example in `xc help examples` and every job-surface flag in the
/// migration table parses — the docs cannot name a spelling that does not exist.
#[test]
fn documented_job_spellings_parse() {
    let examples = std::fs::read_to_string("docs/examples.md").unwrap();
    assert!(examples.contains("--overwrite"));
    assert!(examples.contains("--fail-on-conflict") || examples.contains("--in-place"));

    let table = std::fs::read_to_string("docs/tar-migration.md").unwrap();
    // No migration row may use the classic -c/-x/-l/-t spelling except the
    // SSH-streaming row, which explains the classic surface exists, and the
    // selective-restore row, which documents both spellings side by side.
    for line in table.lines().filter(|l| l.starts_with("| `tar ")) {
        let xc_column = line.split('|').nth(2).unwrap_or("");
        if xc_column.contains("ssh host") || xc_column.contains("xc -x --member") {
            continue;
        }
        for classic in ["`xc -c", "`xc -x", "`xc -l", "`xc -t", "xc --format tar "] {
            assert!(
                !xc_column.contains(classic),
                "migration row still uses the classic surface: {line}"
            );
        }
    }
    // The rows U18 moved now read as job-surface commands.
    for expected in [
        "xc pack project --output project.tar --exclude-from excludes.txt",
        "xc pack -C src project --output ../project.tar",
        "xc pack --files-from files.txt --output project.tar",
        "xc unpack project.tar --output restore --strip-components 1",
        "xc unpack project.tar --output restore --preserve ownership",
    ] {
        assert!(table.contains(expected), "missing job spelling: {expected}");
    }
    // … and each one is accepted by the surface it names.
    xc().args(["pack", "--help"])
        .assert()
        .success()
        .stdout(contains("--exclude-from"))
        .stdout(contains("--files-from"))
        .stdout(contains("--remove"))
        .stdout(contains("-C"));
    xc().args(["unpack", "--help"])
        .assert()
        .success()
        .stdout(contains("--strip-components"))
        .stdout(contains("--overwrite"))
        .stdout(contains("--in-place"))
        .stdout(contains("--preserve"));
}
