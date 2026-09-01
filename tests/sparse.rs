#![cfg(unix)]

//! A10 — sparse-file preservation across the CLI and common tar tools.

use assert_cmd::Command;
use std::fs::{self, File};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// True when the file's allocated 512-byte blocks are visibly fewer than its
/// logical size (i.e. the filesystem really kept holes).
fn is_sparse(path: &Path) -> bool {
    let meta = fs::metadata(path).unwrap();
    meta.blocks() as u64 * 512 < meta.len()
}

/// Create a regular file at `path` with `logical` bytes, writing only `data`
/// regions via pwrite and leaving the rest as holes. No fsync is issued: some
/// APFS volumes allocate the entire file when syncing a freshly truncated one.
fn create_sparse(path: &Path, logical: u64, data: &[(u64, Vec<u8>)]) {
    let file = File::create(path).unwrap();
    file.set_len(logical).unwrap();
    for (offset, bytes) in data {
        file.write_at(bytes, *offset).unwrap();
    }
    drop(file);
}

struct Layout {
    name: &'static str,
    logical: u64,
    data: Vec<(u64, Vec<u8>)>,
}

fn layouts() -> Vec<Layout> {
    let mb = 1024 * 1024usize;
    vec![
        // all-hole file
        Layout {
            name: "allhole.bin",
            logical: 6 * mb as u64,
            data: vec![],
        },
        // leading hole, data at 4M, trailing hole
        Layout {
            name: "leading.bin",
            logical: 8 * mb as u64,
            data: vec![(4 * mb as u64, vec![0xCC; 2 * mb])],
        },
        // middle holes
        Layout {
            name: "middle.bin",
            logical: 8 * mb as u64,
            data: vec![(0, vec![0xAA; 2 * mb]), (5 * mb as u64, vec![0xBB; 2 * mb])],
        },
        // trailing hole
        Layout {
            name: "trailing.bin",
            logical: 8 * mb as u64,
            data: vec![(0, vec![0xDD; 2 * mb])],
        },
        // beyond 4 GiB
        Layout {
            name: "big.bin",
            logical: 5u64 * 1024 * 1024 * 1024,
            data: vec![
                (0, vec![0xEE; 65536]),
                (4u64 * 1024 * 1024 * 1024 + 1024, vec![0xFF; 4096]),
            ],
        },
    ]
}

fn materialize(dir: &Path) -> Vec<Layout> {
    let mut out = Vec::new();
    for layout in layouts() {
        let path = dir.join(layout.name);
        create_sparse(&path, layout.logical, &layout.data);
        out.push(Layout {
            name: layout.name,
            logical: layout.logical,
            data: layout.data,
        });
    }
    out
}

#[test]
fn tar_round_trip_preserves_content_and_holes() {
    let dir = tempdir().unwrap();
    let sources = materialize(dir.path());

    xc().current_dir(dir.path())
        .args(["--tar"])
        .args(sources.iter().map(|s| s.name))
        .arg("out.tar")
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-x", "out.tar", "restore"])
        .assert()
        .success();

    for layout in &sources {
        let original = dir.path().join(layout.name);
        let restored = dir.path().join("restore").join(layout.name);
        verify_content(layout, &restored, &original);
        // On filesystems that can hold holes, a sparse source must restore as
        // sparse (not inflated to its logical size).
        if is_sparse(&original) && is_sparse(&restored) {
            let orig_meta = fs::metadata(&original).unwrap();
            let rest_meta = fs::metadata(&restored).unwrap();
            assert!(
                rest_meta.blocks() as u64 * 512 < layout.logical,
                "{} was not restored sparsely",
                layout.name
            );
            // No more blocks than the source held.
            assert!(
                rest_meta.blocks() <= orig_meta.blocks(),
                "{} used more blocks after restore ({} > {})",
                layout.name,
                rest_meta.blocks(),
                orig_meta.blocks()
            );
        }
    }
}

/// Read a bounded region of a file (holes stay holes; avoids materializing
/// multi-GiB logical contents into memory during the test).
fn read_region(path: &Path, offset: u64, len: usize) -> Vec<u8> {
    let file = File::open(path).unwrap();
    let mut buf = vec![0u8; len];
    let mut got = 0usize;
    while got < len {
        let n = file.read_at(&mut buf[got..], offset + got as u64).unwrap();
        assert!(
            n > 0,
            "{}: unexpected EOF at {}",
            path.display(),
            offset + got as u64
        );
        got += n;
    }
    buf
}

/// The declared sparse layouts encode all non-hole data; comparing the file
/// size plus each data region is enough to prove the restore is faithful.
fn verify_content(layout: &Layout, restored: &Path, original: &Path) {
    assert_eq!(
        fs::metadata(restored).unwrap().len(),
        fs::metadata(original).unwrap().len(),
        "{} size changed",
        layout.name
    );
    for (offset, bytes) in &layout.data {
        let want = read_region(original, *offset, bytes.len());
        let got = read_region(restored, *offset, bytes.len());
        assert_eq!(got, want, "{} data at {offset} changed", layout.name);
        assert_eq!(
            &got, bytes,
            "{} data at {offset} is not the expected payload",
            layout.name
        );
    }
}

#[test]
fn verbose_list_shows_logical_and_allocated_sizes() {
    let dir = tempdir().unwrap();
    let sources = materialize(dir.path());
    xc().current_dir(dir.path())
        .args(["--tar"])
        .args(sources.iter().map(|s| s.name))
        .arg("out.tar")
        .assert()
        .success();

    let out = xc()
        .current_dir(dir.path())
        .args(["-l", "-vv", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&out);

    for layout in &sources {
        let line = stdout
            .lines()
            .find(|l| l.contains(layout.name))
            .unwrap_or_else(|| panic!("{} missing from list", layout.name));
        let fields: Vec<_> = line.split('\t').collect();
        let logical: u64 = fields[0].parse().unwrap();
        let allocated: u64 = fields[1].parse().unwrap();
        assert_eq!(logical, layout.logical, "{line}");
        // Dense members store all bytes; sparse members must show the savings
        // and carry the (sparse) tag.
        if is_sparse(&dir.path().join(layout.name)) {
            assert_eq!(fields.len(), 4, "{line}");
            assert!(allocated < logical, "{line}");
            assert_eq!(fields[3], "(sparse)", "{line}");
        } else {
            assert_eq!(fields.len(), 3, "{line}");
            assert_eq!(allocated, logical, "{line}");
        }
    }
}

fn gtar() -> Option<&'static str> {
    for candidate in ["gtar", "tar"] {
        let ok = StdCommand::new(candidate)
            .arg("--version")
            .output()
            .ok()
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).contains("GNU tar"));
        if ok {
            return Some(candidate);
        }
    }
    None
}

fn bsdtar() -> Option<&'static str> {
    for candidate in ["bsdtar", "tar"] {
        let ok = StdCommand::new(candidate)
            .arg("--version")
            .output()
            .ok()
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).contains("bsdtar"));
        if ok {
            return Some(candidate);
        }
    }
    None
}

#[test]
fn gnu_tar_reads_xc_sparse_archives() {
    let Some(tar) = gtar() else {
        return;
    };
    let dir = tempdir().unwrap();
    let sources = materialize(dir.path());
    let sparse_source = sources.iter().find(|s| is_sparse(&dir.path().join(s.name)));
    let Some(layout) = sparse_source else {
        return; // no sparse file possible on this filesystem
    };

    xc().current_dir(dir.path())
        .args(["--tar"])
        .arg(layout.name)
        .arg("source.tar")
        .assert()
        .success();

    let restore = dir.path().join("gnu");
    fs::create_dir(&restore).unwrap();
    assert!(
        StdCommand::new(tar)
            .current_dir(&restore)
            .args(["-xf", dir.path().join("source.tar").to_str().unwrap()])
            .status()
            .unwrap()
            .success(),
        "GNU tar extract failed"
    );
    let restored = restore.join(layout.name);
    verify_content(layout, &restored, &dir.path().join(layout.name));
    assert!(
        is_sparse(&restored),
        "GNU tar did not restore {} sparsely",
        layout.name
    );
}

#[test]
fn xc_reads_gnu_tar_sparse_archives() {
    let Some(tar) = gtar() else {
        return;
    };
    let dir = tempdir().unwrap();
    let sources = materialize(dir.path());
    let Some(layout) = sources.iter().find(|s| is_sparse(&dir.path().join(s.name))) else {
        return;
    };

    let archive = dir.path().join("gnu-sparse.tar");
    assert!(
        StdCommand::new(tar)
            .current_dir(dir.path())
            .args(["-S", "-cf", archive.to_str().unwrap(), layout.name])
            .status()
            .unwrap()
            .success(),
        "GNU tar -S create failed"
    );

    xc().current_dir(dir.path())
        .args(["-x", "gnu-sparse.tar", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore").join(layout.name);
    verify_content(layout, &restored, &dir.path().join(layout.name));
    assert!(
        is_sparse(&restored),
        "xc did not restore {} sparsely",
        layout.name
    );
}

#[test]
fn xc_reads_bsdtar_sparse_archives() {
    let Some(tar) = bsdtar() else {
        return;
    };
    let dir = tempdir().unwrap();
    let sources = materialize(dir.path());
    let Some(layout) = sources.iter().find(|s| is_sparse(&dir.path().join(s.name))) else {
        return;
    };

    let archive = dir.path().join("bsd-sparse.tar");
    assert!(
        StdCommand::new(tar)
            .current_dir(dir.path())
            .args(["-S", "-cf", archive.to_str().unwrap(), layout.name])
            .status()
            .unwrap()
            .success(),
        "bsdtar -S create failed"
    );

    xc().current_dir(dir.path())
        .args(["-x", "bsd-sparse.tar", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore").join(layout.name);
    verify_content(layout, &restored, &dir.path().join(layout.name));
    assert!(
        is_sparse(&restored),
        "xc did not restore {} sparsely",
        layout.name
    );
}

/// An archive whose GNU sparse map is impossible must be rejected, not
/// materialized into a corrupt file.
#[test]
fn extraction_rejects_impossible_sparse_maps() {
    let dir = tempdir().unwrap();
    // GNU sparse header with overlapping extents: block0 is [512,1536) and
    // block1 starts at 768, inside the first block.
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::GNUSparse);
    header.set_size(1536); // on-disk packed bytes
    header.set_path("evil.bin").unwrap();
    header.set_mode(0o644);
    header.set_mtime(0);
    {
        let gnu = header.as_gnu_mut().unwrap();
        gnu.set_real_size(2048);
        gnu.sparse[0].set_offset(512);
        gnu.sparse[0].set_length(1024);
        gnu.sparse[1].set_offset(768); // overlaps [512,1536)
        gnu.sparse[1].set_length(512);
    }
    header.set_cksum();

    let mut archive = Vec::new();
    archive.extend_from_slice(header.as_bytes());
    archive.extend(std::iter::repeat_n(0xAAu8, 2048)); // padded data
    archive.extend_from_slice(&[0u8; 1024]); // end-of-archive zero blocks
    fs::write(dir.path().join("evil.tar"), archive).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "evil.tar", "restore"])
        .assert()
        .code(4)
        .stderr(predicates::str::contains("sparse"));
    assert!(
        !dir.path().join("restore/evil.bin").exists(),
        "malformed sparse member must not be materialized"
    );
}

/// Non-tar containers cannot represent holes; the dense fallback round-trips
/// content exactly (holes become zeros).
#[test]
fn zip_and_7z_dense_fallback_round_trips_content() {
    let dir = tempdir().unwrap();
    // Non-tar containers cannot represent holes; only small layouts (skipping
    // the multi-GiB one) so the dense fallback stays fast.
    let small = layouts()
        .into_iter()
        .filter(|l| l.logical <= 8 * 1024 * 1024)
        .collect::<Vec<_>>();
    for layout in &small {
        create_sparse(&dir.path().join(layout.name), layout.logical, &layout.data);
    }
    for (flag, ext) in [("--zip", "zip"), ("--7z", "7z")] {
        let archive = format!("out.{ext}");
        xc().current_dir(dir.path())
            .arg(flag)
            .args(small.iter().map(|s| s.name))
            .arg(&archive)
            .assert()
            .success();
        xc().current_dir(dir.path())
            .args(["-x", &archive, &format!("restore-{ext}")])
            .assert()
            .success();
        for layout in &small {
            let restored = dir.path().join(format!("restore-{ext}")).join(layout.name);
            verify_content(layout, &restored, &dir.path().join(layout.name));
        }
    }
}
