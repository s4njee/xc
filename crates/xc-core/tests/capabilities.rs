//! Capability queries (backlog API-8): the data a GUI reads to grey out
//! options is the data requests are validated against and the data the
//! documentation's format matrix is generated from.

use std::fs;
use std::path::{Path, PathBuf};
use xc_core::archive::Format;
use xc_core::capabilities::{self, Availability, Build, ReadFrom};
use xc_core::codec::Filter;
use xc_core::job::{Compress, Create, Request};

#[test]
fn the_documented_format_matrix_is_generated_from_the_capabilities() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/formats.md");
    let docs = fs::read_to_string(&path).unwrap();
    let (begin, end) = ("<!-- capabilities:begin -->\n", "<!-- capabilities:end -->");
    let start = docs.find(begin).expect("begin marker") + begin.len();
    let stop = docs.find(end).expect("end marker");
    let generated = capabilities::markdown_matrix();
    if std::env::var_os("XC_BLESS").is_some() {
        fs::write(
            &path,
            format!("{}{generated}{}", &docs[..start], &docs[stop..]),
        )
        .unwrap();
        return;
    }
    assert_eq!(
        &docs[start..stop],
        generated,
        "docs/formats.md is stale; rerun with XC_BLESS=1"
    );
}

#[test]
fn create_requests_are_validated_against_the_capabilities() {
    let build = Build::compiled();
    for format in capabilities::formats() {
        let support = format.support_with(&build);
        for level in [None].into_iter().chain((0..=40).map(Some)) {
            let request = Request::Create(Create {
                archive: PathBuf::from("out"),
                sources: vec![PathBuf::from("in")],
                format: Some(format),
                level,
                overwrite: false,
            });
            let expected = support.create.is_available()
                && level.is_none_or(|level| {
                    support.levels.is_some_and(|levels| levels.contains(level))
                });
            assert_eq!(
                request.validate().is_ok(),
                expected,
                "{format:?} at level {level:?}"
            );
        }
        if let Format::Tar(filter) = format {
            if filter == Filter::None {
                continue;
            }
            for level in 0..=40 {
                let request = Request::Compress(Compress {
                    input: PathBuf::from("in"),
                    output: PathBuf::from("out"),
                    format: Some(filter),
                    level: Some(level),
                    overwrite: false,
                });
                let expected = support.create.is_available()
                    && support.levels.is_some_and(|levels| levels.contains(level));
                assert_eq!(request.validate().is_ok(), expected, "{filter:?} {level}");
            }
        }
    }
}

#[test]
fn support_reflects_the_build_and_round_trips_through_json() {
    let all = capabilities::all();
    assert_eq!(all.len(), capabilities::formats().len());
    let json = serde_json::to_string(&all).unwrap();
    let back: Vec<capabilities::Support> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, all);

    let zip = Format::Zip.support();
    assert_eq!(
        zip.create.is_available(),
        cfg!(feature = "libarchive"),
        "{zip:?}"
    );
    assert_eq!(zip.read_from, ReadFrom::SeekableFile);
    assert_eq!(
        Format::Tar(Filter::Zstd).support().read_from,
        ReadFrom::Stream
    );
    for support in &all {
        assert!(matches!(support.edit, Availability::NotImplemented { .. }));
    }

    // Without a build that includes them, formats say which feature is
    // missing.
    let bare = Build {
        libarchive: false,
        rar_create: false,
        bzip3: false,
        rar: capabilities::HelperState::Unknown,
    };
    assert_eq!(
        Format::SevenZip.support_with(&bare).list,
        Availability::NotInBuild {
            feature: "libarchive".into()
        }
    );
    assert_eq!(
        Format::Tar(Filter::Bzip3).support_with(&bare).create,
        Availability::NotInBuild {
            feature: "experimental-bzip3".into()
        }
    );
    let missing = Build {
        rar: capabilities::HelperState::Missing,
        ..Build::full()
    };
    assert_eq!(
        Format::Rar.support_with(&missing).create,
        Availability::HelperMissing {
            helper: "rar".into()
        }
    );
}

#[cfg(feature = "rar-create")]
#[test]
fn rar_support_reports_the_helper_it_found() {
    let support = Format::Rar.support();
    let helper = support.helper.expect("the rar helper is reported");
    assert_eq!(helper.name, "rar");
    assert_eq!(support.create.is_available(), helper.path.is_some());
    if helper.path.is_some() {
        let version = helper.version.expect("rar reports a version");
        assert!(
            version.chars().next().unwrap().is_ascii_digit(),
            "{version}"
        );
    }
}

#[cfg(feature = "libarchive")]
#[test]
fn an_archive_on_a_pipe_cannot_be_read_when_its_format_needs_seeking() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    fs::write(&file, "alpha").unwrap();
    let zip = dir.path().join("a.zip");
    xc_core::job::Engine::new()
        .run(Request::Create(Create {
            archive: zip.clone(),
            sources: vec![file],
            format: None,
            level: None,
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();

    let on_disk = capabilities::of_archive(&zip).unwrap();
    assert_eq!(on_disk.format, Format::Zip);
    assert!(on_disk.seekable);
    assert!(on_disk.support.extract.is_available());

    let fifo = dir.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let writer = {
        let (fifo, bytes) = (fifo.clone(), fs::read(&zip).unwrap());
        std::thread::spawn(move || {
            use std::io::Write;
            // The reader stops after the signature; ignore the broken pipe.
            let _ = fs::OpenOptions::new()
                .write(true)
                .open(fifo)
                .and_then(|mut pipe| pipe.write_all(&bytes));
        })
    };
    let piped = capabilities::of_archive(&fifo).unwrap();
    writer.join().unwrap();
    assert_eq!(piped.format, Format::Zip);
    assert!(!piped.seekable);
    assert_eq!(piped.support.extract, Availability::Unsupported);
    assert!(piped.support.create.is_available());
}
