//! Browsing archives (backlog E2): the metadata each format stores
//! (BRW-1).

#[path = "support/zip.rs"]
mod zip;

use std::fs;
use std::path::{Path, PathBuf};
use xc_core::ErrorKind;
use xc_core::archive::Format;
use xc_core::browse::{ArchiveIndex, EntryInfo, EntryKind, Method};
use xc_core::codec::Filter;
use xc_core::job::{Create, Engine, Request};
use xc_core::questions::Timestamp;

fn at(seconds: i64, nanoseconds: u32) -> Option<Timestamp> {
    Some(Timestamp {
        seconds,
        nanoseconds,
    })
}

fn by_name<'a>(entries: &'a [EntryInfo], name: &str) -> &'a EntryInfo {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("no {name} in {entries:#?}"))
}

fn rar_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../xc-cli/tests/fixtures")
        .join(name)
}

/// A ZIP with every field the format can store, in the extras that carry
/// them.
fn rich_zip() -> Vec<u8> {
    let mut plain = zip::Member::file("dir/plain.txt", b"hello hello hello hello");
    plain.method = 8;
    plain.comment = b"a comment".to_vec();
    plain.extra = [
        // Extended timestamp: mtime only, as central records carry it.
        zip::extra(0x5455, &[1, 0x40, 0xe2, 0x01, 0x5f]),
        // Info-ZIP Unix: uid 1000, gid 100.
        zip::extra(0x7875, &[1, 4, 0xe8, 0x03, 0, 0, 4, 100, 0, 0, 0]),
    ]
    .concat();
    let mut ntfs = zip::Member::file("ntfs.bin", b"\0\x01\x02");
    ntfs.made_by = (10 << 8) | 20;
    ntfs.external = 0x20;
    // 2021-01-01T00:00:00.1234567Z as a Windows FILETIME, three times.
    let ticks = (1_609_459_200u64 + 11_644_473_600) * 10_000_000 + 1_234_567;
    let mut times = vec![0, 0, 0, 0, 1, 0, 24, 0];
    for _ in 0..3 {
        times.extend(ticks.to_le_bytes());
    }
    ntfs.extra = zip::extra(0x000a, &times);
    let mut dir = zip::Member::file("dir/", b"");
    dir.external = (0o40755) << 16;
    let mut link = zip::Member::file("link", b"dir/plain.txt");
    link.external = (0o120777) << 16;
    let mut locked = zip::Member::file("locked.txt", b"secret!!");
    locked.flags = 1;
    let mut unicode = zip::Member::file("caf?.txt", b"");
    let crc = crc32fast::hash(b"caf?.txt").to_le_bytes();
    unicode.extra = zip::extra(0x7075, &[&[1][..], &crc, "café.txt".as_bytes()].concat());
    let mut big = zip::Member::file("zip64.bin", b"0123456789");
    big.zip64 = true;
    zip::build(
        &[plain, ntfs, dir, link, locked, unicode, big],
        b"archive comment",
        b"",
    )
}

#[test]
fn zip_entries_carry_every_field_zip_stores() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.zip");
    fs::write(&path, rich_zip()).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    assert_eq!(index.format(), Format::Zip);
    let entries: Vec<_> = index.entries().collect();
    assert_eq!(entries.len(), 7);
    for (at, entry) in entries.iter().enumerate() {
        assert_eq!(entry.id.0 as usize, at, "ids follow archive order");
    }

    let plain = by_name(&entries, "dir/plain.txt");
    assert_eq!(plain.kind, EntryKind::File);
    assert_eq!(plain.raw_name, b"dir/plain.txt");
    assert_eq!(plain.size, 23);
    assert!(plain.packed_size.unwrap() < 23);
    assert_eq!(plain.method, Some(Method::Deflate));
    assert_eq!(
        plain.crc32,
        Some(crc32fast::hash(b"hello hello hello hello"))
    );
    assert!(!plain.encrypted);
    assert_eq!(plain.mode, Some(0o644));
    assert_eq!((plain.uid, plain.gid), (Some(1000), Some(100)));
    assert_eq!(
        (plain.user.as_deref(), plain.group.as_deref()),
        (None, None)
    );
    assert_eq!(plain.modified, at(0x5f01_e240, 0));
    assert_eq!(
        (plain.accessed, plain.changed, plain.created),
        (None, None, None)
    );
    assert_eq!(plain.comment.as_deref(), Some("a comment"));
    assert_eq!(plain.link_target, None);
    assert!(!plain.sparse);

    // Windows: no mode, no owner; NTFS times to 100 ns.
    let ntfs = by_name(&entries, "ntfs.bin");
    assert_eq!(ntfs.method, Some(Method::Stored));
    assert_eq!(ntfs.packed_size, Some(3));
    assert_eq!(ntfs.mode, None);
    assert_eq!((ntfs.uid, ntfs.gid), (None, None));
    let windows = at(1_609_459_200, 123_456_700);
    assert_eq!(
        (ntfs.modified, ntfs.accessed, ntfs.created),
        (windows, windows, windows)
    );
    assert_eq!(ntfs.changed, None);

    let directory = by_name(&entries, "dir");
    assert_eq!(directory.kind, EntryKind::Directory);
    assert_eq!(directory.raw_name, b"dir");
    assert_eq!(directory.mode, Some(0o755));

    let link = by_name(&entries, "link");
    assert_eq!(link.kind, EntryKind::Symlink);
    assert_eq!(link.link_target.as_deref(), Some("dir/plain.txt"));
    assert_eq!(link.mode, Some(0o777));

    assert!(by_name(&entries, "locked.txt").encrypted);

    // The Unicode path extra wins over the stored name.
    let unicode = by_name(&entries, "café.txt");
    assert_eq!(unicode.raw_name, "café.txt".as_bytes());

    let big = by_name(&entries, "zip64.bin");
    assert_eq!((big.size, big.packed_size), (10, Some(10)));
    // Without an extended timestamp, the MS-DOS time, as local time.
    assert!(big.modified.is_some());
}

#[test]
fn a_self_extracting_zip_is_still_a_zip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("setup.exe");
    let stub = [b"MZ".as_slice(), &[0x90; 4000]].concat();
    let mut big = zip::Member::file("inside.txt", b"in");
    big.zip64 = true;
    fs::write(
        &path,
        zip::build(&[zip::Member::file("a", b"a"), big], b"", &stub),
    )
    .unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    assert_eq!(index.format(), Format::Zip);
    let names: Vec<_> = index.entries().map(|entry| entry.name).collect();
    assert_eq!(names, ["a", "inside.txt"]);
}

/// A PAX tar with owners, three times, a comment, links and a GNU sparse
/// member.
fn rich_tar() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    builder
        .append_pax_extensions([
            ("mtime", b"1600000000.25".as_slice()),
            ("atime", b"1600000001.5"),
            ("ctime", b"1600000002"),
            ("LIBARCHIVE.creationtime", b"1500000000"),
            ("uname", b"alice"),
            ("gname", b"staff"),
            ("uid", b"5000000"),
            ("comment", b"made for a test"),
        ])
        .unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_path("docs/readme.txt").unwrap();
    header.set_size(5);
    header.set_mode(0o4750);
    header.set_uid(12);
    header.set_gid(34);
    header.set_mtime(1);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    builder.append(&header, b"hello".as_slice()).unwrap();

    let mut dir = tar::Header::new_gnu();
    dir.set_path("docs/").unwrap();
    dir.set_entry_type(tar::EntryType::Directory);
    dir.set_mode(0o755);
    dir.set_size(0);
    dir.set_mtime(1_600_000_000);
    dir.set_username("bob").unwrap();
    dir.set_groupname("staff").unwrap();
    let gnu = dir.as_gnu_mut().unwrap();
    gnu.atime = *b"13727410400\0"; // 1600000256, in octal
    dir.set_cksum();
    builder.append(&dir, std::io::empty()).unwrap();

    for (name, ty, target) in [
        ("docs/link", tar::EntryType::Symlink, "readme.txt"),
        ("docs/hard", tar::EntryType::Link, "docs/readme.txt"),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_path(name).unwrap();
        header.set_entry_type(ty);
        header.set_link_name(target).unwrap();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_cksum();
        builder.append(&header, std::io::empty()).unwrap();
    }

    // An old GNU sparse member: 4 data bytes at offset 8192 of 10000.
    let mut sparse = tar::Header::new_gnu();
    sparse.set_path("holes.img").unwrap();
    sparse.set_entry_type(tar::EntryType::GNUSparse);
    sparse.set_size(4);
    sparse.set_mode(0o600);
    let gnu = sparse.as_gnu_mut().unwrap();
    gnu.realsize = *b"00000023420\0";
    gnu.sparse[0].offset = *b"00000020000\0";
    gnu.sparse[0].numbytes = *b"00000000004\0";
    sparse.set_cksum();
    builder.append(&sparse, b"DATA".as_slice()).unwrap();
    builder.into_inner().unwrap()
}

fn check_rich_tar(entries: &[EntryInfo]) {
    assert_eq!(entries.len(), 5, "{entries:#?}");
    let readme = by_name(entries, "docs/readme.txt");
    assert_eq!(readme.kind, EntryKind::File);
    assert_eq!(readme.size, 5);
    assert_eq!(readme.mode, Some(0o4750));
    assert_eq!((readme.uid, readme.gid), (Some(5_000_000), Some(34)));
    assert_eq!(readme.user.as_deref(), Some("alice"));
    assert_eq!(readme.group.as_deref(), Some("staff"));
    assert_eq!(readme.modified, at(1_600_000_000, 250_000_000));
    assert_eq!(readme.accessed, at(1_600_000_001, 500_000_000));
    assert_eq!(readme.changed, at(1_600_000_002, 0));
    assert_eq!(readme.created, at(1_500_000_000, 0));
    assert_eq!(readme.comment.as_deref(), Some("made for a test"));
    // Tar compresses no single member and checksums only headers.
    assert_eq!(
        (readme.packed_size, readme.method, readme.crc32),
        (None, None, None)
    );

    let docs = by_name(entries, "docs");
    assert_eq!(docs.kind, EntryKind::Directory);
    assert_eq!(docs.user.as_deref(), Some("bob"));
    assert_eq!(docs.accessed, at(1_600_000_256, 0));
    assert_eq!(docs.created, None);

    let link = by_name(entries, "docs/link");
    assert_eq!(link.kind, EntryKind::Symlink);
    assert_eq!(link.link_target.as_deref(), Some("readme.txt"));
    let hard = by_name(entries, "docs/hard");
    assert_eq!(hard.kind, EntryKind::Hardlink);
    assert_eq!(hard.link_target.as_deref(), Some("docs/readme.txt"));

    let holes = by_name(entries, "holes.img");
    assert!(holes.sparse);
    assert_eq!(holes.size, 10000);
}

#[test]
fn tar_entries_carry_every_field_tar_stores() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.tar");
    fs::write(&path, rich_tar()).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    assert_eq!(index.format(), Format::Tar(Filter::None));
    check_rich_tar(&index.entries().collect::<Vec<_>>());
}

#[test]
fn compressed_tar_entries_match_plain_tar() {
    let dir = tempfile::tempdir().unwrap();
    for (name, filter) in [
        ("rich.tar.gz", Filter::Gzip),
        ("rich.tar.xz", Filter::Xz),
        ("rich.tar.zst", Filter::Zstd),
        ("rich.tar.bz2", Filter::Bzip2),
    ] {
        let path = dir.path().join(name);
        let mut encoder = filter.encoder(Vec::new(), None).unwrap();
        std::io::Write::write_all(&mut encoder, &rich_tar()).unwrap();
        fs::write(&path, encoder.finish().unwrap()).unwrap();
        let index = ArchiveIndex::open(&path).unwrap();
        assert_eq!(index.format(), Format::Tar(filter));
        check_rich_tar(&index.entries().collect::<Vec<_>>());
    }
}

#[test]
fn seven_zip_entries_carry_what_libarchive_reports() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::write(source.join("sub/a.txt"), "seven").unwrap();
    filetime::set_file_mtime(
        source.join("sub/a.txt"),
        filetime::FileTime::from_unix_time(1_234_567_890, 0),
    )
    .unwrap();
    let archive = dir.path().join("a.7z");
    Engine::new()
        .run(Request::Create(Create {
            archive: archive.clone(),
            sources: vec![source],
            format: None,
            level: None,
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();
    let index = ArchiveIndex::open(&archive).unwrap();
    assert_eq!(index.format(), Format::SevenZip);
    let entries: Vec<_> = index.entries().collect();
    let file = entries
        .iter()
        .find(|entry| entry.name.ends_with("sub/a.txt"))
        .unwrap();
    assert_eq!(file.kind, EntryKind::File);
    assert_eq!(file.size, 5);
    assert_eq!(file.modified.map(|time| time.seconds), Some(1_234_567_890));
    assert!(file.mode.is_some());
    // libarchive does not report 7z's method, CRC or packed size.
    assert_eq!(
        (file.method, file.crc32, file.packed_size),
        (None, None, None)
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.kind == EntryKind::Directory && entry.name.ends_with("sub"))
    );
}

#[test]
fn rar_entries_carry_what_libarchive_reports() {
    let index = ArchiveIndex::open(rar_fixture("rar4.rar")).unwrap();
    assert_eq!(index.format(), Format::Rar);
    let entries: Vec<_> = index.entries().collect();
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "test.txt",
            "testlink",
            "testdir/test.txt",
            "testdir",
            "testemptydir"
        ]
    );
    let link = by_name(&entries, "testlink");
    assert_eq!(link.kind, EntryKind::Symlink);
    assert_eq!(link.link_target.as_deref(), Some("test.txt"));
    assert_eq!(by_name(&entries, "testdir").kind, EntryKind::Directory);
    let text = by_name(&entries, "test.txt");
    assert_eq!(text.size, 20);
    assert!(text.modified.is_some());

    let index = ArchiveIndex::open(rar_fixture("rar5.rar")).unwrap();
    let entries: Vec<_> = index.entries().collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (entries[0].name.as_str(), entries[0].size),
        ("test.bin", 1200)
    );

    let index = ArchiveIndex::open(rar_fixture("rar4-encrypted.rar")).unwrap();
    assert!(index.entries().all(|entry| entry.encrypted));
}

#[test]
fn what_is_not_an_archive_fails_with_a_kind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    fs::write(
        &path,
        "just some text, long enough to fill a tar header? no",
    )
    .unwrap();
    let error = ArchiveIndex::open(&path).unwrap_err();
    assert!(
        matches!(error.kind(), ErrorKind::NotAnArchive | ErrorKind::Truncated),
        "{error:#}"
    );
    assert_eq!(error.archive(), Some(path.as_path()));
    let empty = dir.path().join("empty.zip");
    fs::write(&empty, "").unwrap();
    assert_eq!(
        ArchiveIndex::open(&empty).unwrap_err().kind(),
        &ErrorKind::NotAnArchive
    );
}

#[test]
fn entries_round_trip_through_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.zip");
    fs::write(&path, rich_zip()).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    for entry in index.entries() {
        let json = serde_json::to_string(&entry).unwrap();
        assert_eq!(serde_json::from_str::<EntryInfo>(&json).unwrap(), entry);
    }
    let plain = serde_json::to_value(index.entry(xc_core::browse::EntryId(0)).unwrap()).unwrap();
    assert_eq!(plain["method"], serde_json::json!({"method": "deflate"}));
    assert_eq!(plain["kind"], "file");
}
