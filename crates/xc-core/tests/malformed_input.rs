//! Damaged archives fail as `Corrupt` or `Truncated`: never as an I/O error,
//! an unclassified error or a panic (backlog API-5).

use std::fs;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use xc_core::archive::{self, Format};
use xc_core::codec::Filter;
use xc_core::entry::{Extractor, Restore};
use xc_core::progress::Progress;
use xc_core::{ErrorKind, Sink};

fn formats() -> Vec<(Format, &'static str)> {
    let mut formats = vec![
        (Format::Tar(Filter::None), "tar"),
        (Format::Tar(Filter::Gzip), "tar.gz"),
        (Format::Tar(Filter::Bzip2), "tar.bz2"),
        (Format::Tar(Filter::Xz), "tar.xz"),
        (Format::Tar(Filter::Zstd), "tar.zst"),
    ];
    if cfg!(feature = "libarchive") {
        formats.extend([(Format::Zip, "zip"), (Format::SevenZip, "7z")]);
    }
    formats
}

fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect()
}

fn archive(dir: &Path, format: Format, suffix: &str) -> Vec<u8> {
    let tree = dir.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a"), payload(40_000, 1)).unwrap();
    fs::write(tree.join("sub/b"), payload(30_000, 2)).unwrap();
    fs::write(tree.join("sub/c"), b"short").unwrap();
    let path = dir.join(format!("good.{suffix}"));
    format
        .create(
            Sink::File(&path),
            None,
            [(tree, PathBuf::from("tree"))],
            true,
            &Progress::default(),
        )
        .unwrap();
    fs::read(path).unwrap()
}

/// List every member and read its payload, then extract everything.
fn read_all(path: &Path, out: &Path) -> xc_core::Result<()> {
    archive::visit(path, |_, data| {
        io::copy(data, &mut io::sink())?;
        Ok(())
    })?;
    fs::create_dir_all(out)?;
    let mut extractor = Extractor::new(out, true, false, 0)?;
    archive::visit(path, |entry, data| {
        extractor.entry_with(entry, data, Restore::default())
    })?;
    extractor.finish()
}

/// Truncations at several points and corruptions of headers and payload.
fn damage(good: &[u8]) -> Vec<(String, Vec<u8>)> {
    let len = good.len();
    let mut cases = Vec::new();
    for cut in [len / 4, len / 2, len * 3 / 4, len - 1] {
        cases.push((format!("truncated at {cut}"), good[..cut].to_vec()));
    }
    for at in [16, 64, 148, 600, len / 3, len / 2, len - 40] {
        let mut bad = good.to_vec();
        for byte in &mut bad[at..(at + 24).min(len)] {
            *byte ^= 0x5a;
        }
        cases.push((format!("corrupted at {at}"), bad));
    }
    cases
}

#[test]
fn damaged_archives_are_corrupt_or_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let mut report = Vec::new();
    for (format, suffix) in formats() {
        let good = archive(dir.path(), format, suffix);
        for (case, bytes) in damage(&good) {
            let path = dir.path().join(format!("bad.{suffix}"));
            fs::write(&path, &bytes).unwrap();
            let out = dir.path().join("out");
            let _ = fs::remove_dir_all(&out);
            let result = panic::catch_unwind(AssertUnwindSafe(|| read_all(&path, &out)));
            let outcome = match result {
                Err(_) => "panic".to_owned(),
                Ok(Ok(())) => "ok".to_owned(),
                Ok(Err(error)) => format!("{} ({error:#})", error.code()),
            };
            report.push(format!("{suffix:8} {case:20} {outcome}"));
        }
    }
    let bad: Vec<_> = report
        .iter()
        .filter(|line| {
            !line.contains(" corrupt (") && !line.contains(" truncated (") && !line.contains(" ok")
        })
        .collect();
    println!("{}", report.join("\n"));
    assert!(bad.is_empty(), "misclassified:\n{bad:#?}");
}

#[test]
fn inputs_that_are_not_archives() {
    let dir = tempfile::tempdir().unwrap();
    let cases: [(&str, &[u8]); 3] = [
        ("empty", b""),
        ("text", b"hello, this is not an archive at all\n"),
        ("noise", &payload(4096, 9)),
    ];
    for (name, bytes) in cases {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let error = archive::visit(&path, |_, _| Ok(())).unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::NotAnArchive, "{name}: {error:#}");
    }
}

#[test]
fn damaged_compressed_streams() {
    let mut report = Vec::new();
    for filter in [Filter::Gzip, Filter::Bzip2, Filter::Xz, Filter::Zstd] {
        let mut good = Vec::new();
        filter
            .encode(
                &mut good,
                None,
                |out| {
                    out.write_all(&payload(100_000, 3))?;
                    Ok(())
                },
                || {},
            )
            .unwrap();
        for (case, bytes) in damage(&good) {
            let result = filter
                .reader(io::Cursor::new(bytes))
                .and_then(|mut reader| Ok(io::copy(&mut reader, &mut io::sink())?));
            if let Err(error) = result {
                report.push(format!("{filter:?} {case}: {} ({error:#})", error.code()));
            }
        }
    }
    let bad: Vec<_> = report
        .iter()
        .filter(|line| !line.contains(": corrupt (") && !line.contains(": truncated ("))
        .collect();
    println!("{}", report.join("\n"));
    assert!(bad.is_empty(), "misclassified:\n{bad:#?}");
}
