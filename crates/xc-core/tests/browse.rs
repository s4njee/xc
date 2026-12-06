//! Browsing archives (backlog E2): the metadata each format stores
//! (BRW-1), reading members, the cache and opening as a job (BRW-2), and
//! the directory tree (BRW-3).

#[path = "support/zip.rs"]
mod zip;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use xc_core::ErrorKind;
use xc_core::archive::Format;
use xc_core::browse::{
    ArchiveIndex, EntryId, EntryInfo, EntryKind, IndexCache, ListOptions, Method, NodeId,
    OpenOptions, SortBy, UnsafeName,
};
use xc_core::codec::Filter;
use xc_core::job::{Create, Engine, Request};
use xc_core::progress::{Event, Phase};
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

// BRW-2: reading members, the cache, and opening as a job.

fn read_all(index: &ArchiveIndex, name: &str) -> Vec<u8> {
    let entry = index
        .entries()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("no {name}"));
    let mut contents = Vec::new();
    std::io::Read::read_to_end(&mut index.read(entry.id).unwrap(), &mut contents)
        .unwrap_or_else(|error| panic!("reading {name}: {error}"));
    contents
}

#[test]
fn zip_members_read_back_and_check_their_crc() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.zip");
    fs::write(&path, rich_zip()).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    assert_eq!(
        read_all(&index, "dir/plain.txt"),
        b"hello hello hello hello"
    );
    assert_eq!(read_all(&index, "ntfs.bin"), b"\0\x01\x02");
    assert_eq!(read_all(&index, "zip64.bin"), b"0123456789");
    let locked = index.entries().find(|e| e.name == "locked.txt").unwrap();
    assert_eq!(
        index.read(locked.id).unwrap_err().kind(),
        &ErrorKind::PasswordRequired
    );
    let directory = index.entries().find(|e| e.name == "dir").unwrap();
    assert_eq!(
        index.read(directory.id).unwrap_err().kind(),
        &ErrorKind::InvalidRequest
    );

    // A member whose bytes do not match its CRC fails at the end.
    let mut damaged = rich_zip();
    let at = damaged
        .windows(4)
        .position(|window| window == b"\0\x01\x02P")
        .unwrap();
    damaged[at + 1] = 9;
    fs::write(&path, &damaged).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    let ntfs = index.entries().find(|e| e.name == "ntfs.bin").unwrap();
    let mut out = Vec::new();
    let error =
        std::io::Read::read_to_end(&mut index.read(ntfs.id).unwrap(), &mut out).unwrap_err();
    assert!(error.to_string().contains("CRC"), "{error}");
}

#[test]
fn tar_members_read_back_including_links_and_holes() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("rich.tar");
    fs::write(&plain, rich_tar()).unwrap();
    let gz = dir.path().join("rich.tar.gz");
    let mut encoder = Filter::Gzip.encoder(Vec::new(), None).unwrap();
    std::io::Write::write_all(&mut encoder, &rich_tar()).unwrap();
    fs::write(&gz, encoder.finish().unwrap()).unwrap();
    for path in [plain, gz] {
        let index = ArchiveIndex::open(&path).unwrap();
        assert_eq!(read_all(&index, "docs/readme.txt"), b"hello");
        // A hard link reads what it links to.
        assert_eq!(read_all(&index, "docs/hard"), b"hello");
        let holes = read_all(&index, "holes.img");
        assert_eq!(holes.len(), 10000);
        assert_eq!(&holes[8192..8196], b"DATA");
        assert!(holes[..8192].iter().all(|&byte| byte == 0));
    }
}

#[test]
fn seven_zip_and_rar_members_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    fs::create_dir(&source).unwrap();
    let payload: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
    fs::write(source.join("a.bin"), &payload).unwrap();
    fs::write(source.join("b.txt"), "second").unwrap();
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
    let name = |suffix: &str| {
        index
            .entries()
            .find(|entry| entry.name.ends_with(suffix))
            .unwrap()
            .name
    };
    assert_eq!(read_all(&index, &name("b.txt")), b"second");
    assert_eq!(read_all(&index, &name("a.bin")), payload);

    let index = ArchiveIndex::open(rar_fixture("rar5.rar")).unwrap();
    assert_eq!(read_all(&index, "test.bin").len(), 1200);
    let index = ArchiveIndex::open(rar_fixture("rar4.rar")).unwrap();
    assert_eq!(read_all(&index, "testdir/test.txt").len(), 20);
    let index = ArchiveIndex::open(rar_fixture("rar4-encrypted.rar")).unwrap();
    let foo = index.entries().next().unwrap();
    assert_eq!(
        index.read(foo.id).unwrap_err().kind(),
        &ErrorKind::PasswordRequired
    );
}

#[test]
fn dropping_a_member_reader_early_is_fine() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.tar.gz");
    let mut builder = tar::Builder::new(Vec::new());
    let data = vec![7u8; 4 << 20];
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "big", data.as_slice())
        .unwrap();
    let mut encoder = Filter::Gzip.encoder(Vec::new(), None).unwrap();
    std::io::Write::write_all(&mut encoder, &builder.into_inner().unwrap()).unwrap();
    fs::write(&path, encoder.finish().unwrap()).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    for _ in 0..20 {
        let mut reader = index.read(xc_core::browse::EntryId(0)).unwrap();
        let mut head = [0u8; 100];
        std::io::Read::read_exact(&mut reader, &mut head).unwrap();
        assert_eq!(head, [7; 100]);
    }
}

#[test]
fn reading_a_changed_archive_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.zip");
    fs::write(&path, rich_zip()).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"appended")
        .unwrap();
    let error = index.read(xc_core::browse::EntryId(0)).unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::SourceChanged);
}

#[test]
fn the_cache_returns_the_same_index_until_the_archive_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.tar");
    fs::write(&path, rich_tar()).unwrap();
    let cache = IndexCache::new(dir.path().join("cache"));
    let options = OpenOptions::new().cache(cache.clone());
    let first = ArchiveIndex::open_with(&path, &options).unwrap();
    assert!(!first.is_cached());
    let second = ArchiveIndex::open_with(&path, &options).unwrap();
    assert!(second.is_cached());
    assert_eq!(
        first.entries().collect::<Vec<_>>(),
        second.entries().collect::<Vec<_>>()
    );
    assert_eq!(read_all(&second, "holes.img")[8192..8196], *b"DATA");

    // Any change to the archive's size or time sends the next open back
    // to the archive.
    filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(1, 0)).unwrap();
    let third = ArchiveIndex::open_with(&path, &options).unwrap();
    assert!(!third.is_cached());
    assert!(
        ArchiveIndex::open_with(&path, &options)
            .unwrap()
            .is_cached()
    );

    // A damaged cache file is ignored, not trusted.
    for entry in fs::read_dir(cache.dir()).unwrap() {
        let file = entry.unwrap().path();
        let mut bytes = fs::read(&file).unwrap();
        bytes.truncate(bytes.len() / 2);
        fs::write(&file, bytes).unwrap();
    }
    let fourth = ArchiveIndex::open_with(&path, &options).unwrap();
    assert!(!fourth.is_cached());
    assert_eq!(fourth.len(), 5);
}

#[test]
fn opening_as_a_job_reports_scanning_and_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.zip");
    fs::write(&path, rich_zip()).unwrap();
    let opening = Engine::new().open(&path, OpenOptions::new()).unwrap();
    let mut events = Vec::new();
    while let Some(event) = opening.events().recv() {
        events.push(event);
    }
    let index = opening.wait().unwrap();
    assert_eq!(index.len(), 7);
    assert!(
        matches!(events.first(), Some(Event::Totals { .. })),
        "{events:?}"
    );
    assert!(
        events.contains(&Event::Phase(Phase::Scanning)),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(Event::Finished(_))),
        "{events:?}"
    );

    // A compressed tar of many members takes long enough to cancel.
    let big = dir.path().join("many.tar.gz");
    let mut builder = tar::Builder::new(Vec::new());
    for n in 0..20_000 {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, format!("file{n}"), std::io::empty())
            .unwrap();
    }
    let mut encoder = Filter::Gzip.encoder(Vec::new(), None).unwrap();
    std::io::Write::write_all(&mut encoder, &builder.into_inner().unwrap()).unwrap();
    fs::write(&big, encoder.finish().unwrap()).unwrap();
    let opening = Engine::new().open(&big, OpenOptions::new()).unwrap();
    let cancelled = std::time::Instant::now();
    opening.cancel();
    let error = opening.wait().unwrap_err();
    assert!(error.is_cancelled(), "{error:#}");
    assert!(cancelled.elapsed() < std::time::Duration::from_millis(250));
}

/// Names that archives really contain: spelled several ways, stored twice,
/// without their directories, or unsafe to extract as they are.
const MALFORMED: &[(&str, &[u8])] = &[
    ("a/b.txt", b"old"),
    ("./a/c.txt", b"cc"),
    ("a//d.txt", b"ddd"),
    ("deep/er/still/file.txt", b"four"),
    ("/etc/passwd", b"root"),
    ("../escape.txt", b"up"),
    ("x/../../y.txt", b"up2"),
    ("line\nbreak.txt", b"nl"),
    ("./a/b.txt", b"new"),
    ("empty/", b""),
    ("./", b""),
];

fn malformed_zip() -> Vec<u8> {
    let members: Vec<_> = MALFORMED
        .iter()
        .map(|(name, data)| {
            let mut member = zip::Member::file(name, data);
            if name.ends_with('/') {
                member.external = 0o40755 << 16;
            }
            member
        })
        .collect();
    zip::build(&members, b"", b"")
}

fn malformed_tar() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, data) in MALFORMED {
        let mut header = tar::Header::new_gnu();
        // Raw bytes: the tar crate refuses to write such names itself.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(if name.ends_with('/') {
            tar::EntryType::Directory
        } else {
            tar::EntryType::Regular
        });
        header.set_cksum();
        builder.append(&header, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

/// Every entry is in exactly one node, every node is where its path says,
/// and every directory's totals add up.
fn assert_consistent(index: &ArchiveIndex) {
    let tree = index.tree();
    let mut seen = vec![0; index.len()];
    let mut stack = vec![tree.root()];
    let mut nodes = 0;
    while let Some(id) = stack.pop() {
        nodes += 1;
        let node = tree.node(id).unwrap();
        assert_eq!(tree.lookup(&node.path), Some(id), "{node:?}");
        assert_eq!(node.path, tree.path(id));
        assert_eq!(node.entry, node.versions.last().copied());
        assert_eq!(node.implicit, node.versions.is_empty());
        for version in &node.versions {
            seen[version.0 as usize] += 1;
            assert_eq!(tree.node_of(*version), Some(id));
        }
        let page = tree.list(id, &ListOptions::new());
        assert_eq!(page.total, node.children as usize);
        let own = node
            .entry
            .and_then(|entry| index.entry(entry))
            .filter(|entry| entry.kind == EntryKind::File)
            .map_or(0, |entry| entry.size);
        let below: u64 = page.nodes.iter().map(|child| child.size).sum();
        assert_eq!(node.size, own + below, "{node:?}");
        let counted: u64 = page.nodes.iter().map(|child| child.entries).sum();
        assert_eq!(node.entries, counted + u64::from(node.entry.is_some()));
        for child in page.nodes {
            assert_eq!(tree.parent(child.id), Some(id));
            if node.unsafe_name.is_some() {
                assert!(child.unsafe_name.is_some(), "{child:?}");
            }
            stack.push(child.id);
        }
    }
    assert_eq!(nodes, tree.len());
    assert!(seen.iter().all(|&count| count == 1), "{seen:?}");
}

#[test]
fn the_tree_is_consistent_for_malformed_paths() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [("bad.zip", malformed_zip()), ("bad.tar", malformed_tar())] {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        let index = ArchiveIndex::open(&path).unwrap();
        assert_consistent(&index);
        let tree = index.tree();

        // `./a`, `a//` and `a` are one directory, made up since no entry
        // names it.
        let a = tree.node(tree.lookup("a").unwrap()).unwrap();
        assert!(a.implicit, "{name}");
        assert_eq!(a.kind, EntryKind::Directory);
        // Entries in effect: `b.txt` once, though stored twice.
        assert_eq!((a.children, a.entries, a.size), (3, 3, 3 + 2 + 3), "{name}");

        // Stored twice: both kept, the later one in effect.
        let b = tree.node(tree.lookup("./a/b.txt").unwrap()).unwrap();
        assert_eq!(b.versions, [EntryId(0), EntryId(8)], "{name}");
        assert_eq!(b.entry, Some(EntryId(8)));
        let mut contents = String::new();
        index
            .read(b.entry.unwrap())
            .unwrap()
            .read_to_string(&mut contents)
            .unwrap();
        assert_eq!(contents, "new", "{name}");

        let deep = tree.lookup("deep/er/still").unwrap();
        assert!(tree.node(deep).unwrap().implicit);
        assert_eq!(tree.node(tree.lookup("deep").unwrap()).unwrap().size, 4);

        // Unsafe names are listed and flagged, apart from safe ones.
        let flagged = |path: &str| tree.node(tree.lookup(path).unwrap()).unwrap().unsafe_name;
        assert_eq!(flagged("/etc/passwd"), Some(UnsafeName::Absolute));
        assert_eq!(flagged("/"), Some(UnsafeName::Absolute));
        assert_eq!(tree.lookup("etc"), None);
        assert_eq!(flagged("../escape.txt"), Some(UnsafeName::ParentDirectory));
        assert_eq!(flagged("x"), None);
        assert_eq!(flagged("x/../../y.txt"), Some(UnsafeName::ParentDirectory));
        assert_eq!(
            flagged("line\nbreak.txt"),
            Some(UnsafeName::ControlCharacter)
        );
        assert_eq!(flagged("a/b.txt"), None);

        // `./` names the root itself.
        let root = tree.node(tree.root()).unwrap();
        assert!(!root.implicit);
        assert_eq!(root.entries, MALFORMED.len() as u64 - 1);
        assert!(tree.node(tree.lookup("empty").unwrap()).unwrap().children == 0);
    }
}

#[test]
fn directories_list_sorted_filtered_and_paged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("list.zip");
    let mut members = vec![
        zip::Member::file("file10.txt", b"1234567890"),
        zip::Member::file("File2.txt", b"12"),
        zip::Member::file("file1.txt", b"1"),
        zip::Member::file("zdir/inner.txt", b"123"),
        zip::Member::file("adir/", b""),
    ];
    members[4].external = 0o40755 << 16;
    fs::write(&path, zip::build(&members, b"", b"")).unwrap();
    let index = ArchiveIndex::open(&path).unwrap();
    let tree = index.tree();
    let names = |options: ListOptions| -> Vec<String> {
        tree.list(tree.root(), &options)
            .nodes
            .into_iter()
            .map(|node| node.name)
            .collect()
    };
    assert_eq!(
        names(ListOptions::new()),
        ["adir", "zdir", "file1.txt", "File2.txt", "file10.txt"]
    );
    assert_eq!(
        names(ListOptions::new().sort(SortBy::Size, true)),
        ["zdir", "adir", "file10.txt", "File2.txt", "file1.txt"]
    );
    let mut flat = ListOptions::new().sort(SortBy::Archive, false);
    flat.directories_first = false;
    assert_eq!(
        names(flat),
        ["file10.txt", "File2.txt", "file1.txt", "zdir", "adir"]
    );
    assert_eq!(
        names(ListOptions::new().filter("FILE1")),
        ["file1.txt", "file10.txt"]
    );
    let page = tree.list(tree.root(), &ListOptions::new().page(1, 2));
    assert_eq!(page.total, 5);
    let paged: Vec<_> = page.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(paged, ["zdir", "file1.txt"]);
    assert_eq!(tree.list(NodeId(999), &ListOptions::new()).total, 0);

    // A node serializes for a GUI that talks JSON.
    let zdir = tree.node(tree.lookup("zdir").unwrap()).unwrap();
    let json = serde_json::to_value(&zdir).unwrap();
    assert_eq!(json["path"], "zdir");
    assert_eq!(json["kind"], "directory");
    assert_eq!(json["implicit"], true);
    assert_eq!(json["size"], 3);
    assert_eq!(json["packed_size"], 3);
    assert_eq!(json["unsafe_name"], serde_json::Value::Null);
}
