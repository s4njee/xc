//! The job API (backlog API-1): requests are plain serializable data, invalid
//! requests fail before any I/O, and jobs run on their own threads with
//! their own events and cancellation.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use xc_core::archive::Format;
use xc_core::codec::Filter;
use xc_core::job::{
    Compress, Convert, Create, Decompress, Edit, Engine, Extract, JobResult, List, MemberKind,
    Open, Outcome, Request, Status, Test,
};
use xc_core::progress::{Event, Phase};
use xc_core::questions::OnConflict;
use xc_core::{ErrorKind, Result};

fn tree(dir: &Path) -> PathBuf {
    let root = dir.join("tree");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "alpha\n".repeat(2000)).unwrap();
    fs::write(root.join("sub/b.txt"), "beta\n".repeat(3000)).unwrap();
    root
}

fn every_request(dir: &Path) -> Vec<Request> {
    let p = |name: &str| dir.join(name);
    vec![
        Request::Open(Open {
            archive: p("a.tar"),
        }),
        Request::List(List {
            archive: p("a.zip"),
            print_names: true,
        }),
        Request::Extract(Extract {
            archive: p("a.7z"),
            destination: p("out"),
            conflicts: OnConflict::Ask,
            strip_components: 1,
            members: vec![PathBuf::from("docs")],
            keep_going: true,
        }),
        Request::Create(Create {
            archive: p("a.tar.zst"),
            sources: vec![p("tree"), p("other")],
            format: Some(Format::Tar(Filter::Zstd)),
            level: Some(19),
            overwrite: false,
        }),
        Request::Test(Test {
            archive: p("a.tar.xz"),
        }),
        Request::Edit(Edit {
            archive: p("a.tar"),
            add: vec![p("new")],
            remove: vec![PathBuf::from("old")],
        }),
        Request::Convert(Convert {
            archive: p("a.tar"),
            output: p("a.zip"),
            format: Some(Format::Zip),
            level: None,
            overwrite: true,
        }),
        Request::Compress(Compress {
            input: p("log"),
            output: p("log.gz"),
            format: Some(Filter::Gzip),
            level: Some(9),
            overwrite: false,
        }),
        Request::Decompress(Decompress {
            input: PathBuf::from("-"),
            output: PathBuf::from("-"),
            overwrite: false,
        }),
    ]
}

#[test]
fn requests_round_trip_through_json() {
    let requests = every_request(Path::new("/queue"));
    let json = serde_json::to_string_pretty(&requests).unwrap();
    let back: Vec<Request> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, requests);
    // Options a GUI leaves out take their defaults.
    let minimal: Request =
        serde_json::from_str(r#"{"op": "extract", "archive": "a.tar", "destination": "out"}"#)
            .unwrap();
    assert_eq!(
        minimal,
        Request::Extract(Extract {
            archive: "a.tar".into(),
            destination: "out".into(),
            conflicts: OnConflict::Fail,
            strip_components: 0,
            members: vec![],
            keep_going: false,
        })
    );
}

#[test]
fn invalid_requests_fail_before_any_io() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let invalid = [
        Request::Create(Create {
            archive: dir.path().join("out.unknown"),
            sources: vec![missing.clone()],
            format: None,
            level: None,
            overwrite: false,
        }),
        Request::Create(Create {
            archive: dir.path().join("out.tar.gz"),
            sources: vec![missing.clone()],
            format: None,
            level: Some(10),
            overwrite: false,
        }),
        Request::Create(Create {
            archive: dir.path().join("out.tar"),
            sources: vec![],
            format: None,
            level: None,
            overwrite: false,
        }),
        Request::Compress(Compress {
            input: missing.clone(),
            output: dir.path().join("out.unknown"),
            format: None,
            level: None,
            overwrite: false,
        }),
        Request::Compress(Compress {
            input: missing.clone(),
            output: dir.path().join("out.zst"),
            format: None,
            level: Some(23),
            overwrite: false,
        }),
        Request::Convert(Convert {
            archive: missing.clone(),
            output: dir.path().join("out.rar"),
            format: None,
            level: Some(6),
            overwrite: false,
        }),
        // The engine never writes to the process's standard output.
        Request::List(List {
            archive: missing.clone(),
            print_names: true,
        }),
        Request::Compress(Compress {
            input: missing.clone(),
            output: "-".into(),
            format: Some(Filter::Gzip),
            level: None,
            overwrite: false,
        }),
    ];
    let engine = Engine::new();
    for request in invalid {
        let error = engine.start(request.clone()).err().expect("refused");
        // The missing input would have been an I/O error had the job run.
        assert_eq!(
            error.kind(),
            &ErrorKind::InvalidRequest,
            "{request:?}: {error:#}"
        );
    }
    let edit = engine
        .start(Request::Edit(Edit {
            archive: missing,
            add: vec![],
            remove: vec![],
        }))
        .err()
        .expect("refused");
    assert_eq!(edit.kind(), &ErrorKind::UnsupportedFormat);
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        0,
        "nothing written"
    );
}

fn collect(handle: xc_core::job::JobHandle) -> (Result<Outcome>, Vec<Event>) {
    let (result, events) = collect_result(handle);
    (result.into_outcome(), events)
}

fn collect_result(handle: xc_core::job::JobHandle) -> (JobResult, Vec<Event>) {
    let mut events = Vec::new();
    while !handle.is_finished() {
        events.extend(handle.events().recv_timeout(Duration::from_millis(10)));
    }
    while let Some(event) = handle.events().try_recv() {
        events.push(event);
    }
    (handle.wait(), events)
}

#[test]
fn jobs_run_on_their_own_threads_and_report_events() {
    let dir = tempfile::tempdir().unwrap();
    let root = tree(dir.path());
    let engine = Engine::new();
    let archive = dir.path().join("tree.tar.gz");

    let create = engine
        .start(Request::Create(Create {
            archive: archive.clone(),
            sources: vec![root.clone()],
            format: None,
            level: None,
            overwrite: false,
        }))
        .unwrap();
    let first = create.id();
    let (outcome, events) = collect(create);
    assert_eq!(
        outcome.unwrap(),
        Outcome::Created {
            format: Format::Tar(Filter::Gzip)
        }
    );
    assert!(
        matches!(events.last(), Some(Event::Finished(_))),
        "{events:?}"
    );

    let open = engine
        .run(Request::Open(Open {
            archive: archive.clone(),
        }))
        .into_outcome()
        .unwrap();
    let Outcome::Opened {
        format,
        seekable,
        support,
    } = open
    else {
        panic!("not opened: {open:?}");
    };
    assert_eq!(format, Format::Tar(Filter::Gzip));
    assert!(seekable);
    assert!(support.extract.is_available());

    let list = engine
        .start(Request::List(List {
            archive: archive.clone(),
            print_names: false,
        }))
        .unwrap();
    assert_ne!(list.id(), first);
    let (outcome, events) = collect(list);
    let Outcome::Listed { members } = outcome.unwrap() else {
        panic!("not a listing");
    };
    // Absolute sources keep their path, less the leading `/`, as names.
    let b = members
        .iter()
        .find(|m| m.path.ends_with("tree/sub/b.txt"))
        .unwrap_or_else(|| panic!("{members:?}"));
    assert_eq!((b.kind.clone(), b.size), (MemberKind::File, 15_000));
    assert!(events.contains(&Event::Phase(Phase::Reading)));
    let started = events
        .iter()
        .filter(|e| matches!(e, Event::EntryStarted { .. }))
        .count();
    assert_eq!(started, members.len());

    let test = engine
        .run(Request::Test(Test {
            archive: archive.clone(),
        }))
        .into_outcome()
        .unwrap();
    assert_eq!(
        test,
        Outcome::Tested {
            entries: members.len() as u64
        }
    );

    let out = dir.path().join("out");
    let extracted = engine
        .run(Request::Extract(Extract {
            archive: archive.clone(),
            destination: out.clone(),
            conflicts: OnConflict::Fail,
            strip_components: 0,
            members: vec![],
            keep_going: false,
        }))
        .into_outcome()
        .unwrap();
    assert_eq!(
        extracted,
        Outcome::Extracted {
            entries: members.len() as u64
        }
    );
    assert_eq!(
        fs::read(out.join(&b.path)).unwrap(),
        fs::read(root.join("sub/b.txt")).unwrap()
    );

    let converted = engine
        .run(Request::Convert(Convert {
            archive: archive.clone(),
            output: dir.path().join("tree.tar.xz"),
            format: None,
            level: None,
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();
    assert!(matches!(converted, Outcome::Converted { .. }));
    let relisted = engine
        .run(Request::List(List {
            archive: dir.path().join("tree.tar.xz"),
            print_names: false,
        }))
        .into_outcome()
        .unwrap();
    let Outcome::Listed { members: again } = relisted else {
        panic!("not a listing");
    };
    // Every member survives with its name and size. Staging adds entries
    // for parent directories the original only implied.
    for member in &members {
        assert!(
            again
                .iter()
                .any(|m| m.path == member.path && m.size == member.size),
            "{member:?} missing from {again:?}"
        );
    }
    assert!(
        again
            .iter()
            .all(|m| members.contains(m) || m.kind == MemberKind::Directory)
    );

    let compressed = dir.path().join("a.txt.zst");
    engine
        .run(Request::Compress(Compress {
            input: root.join("a.txt"),
            output: compressed.clone(),
            format: None,
            level: None,
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();
    let restored = dir.path().join("a.txt");
    let outcome = engine
        .run(Request::Decompress(Decompress {
            input: compressed,
            output: restored.clone(),
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();
    assert_eq!(
        outcome,
        Outcome::Decompressed {
            format: Filter::Zstd
        }
    );
    assert_eq!(
        fs::read(restored).unwrap(),
        fs::read(root.join("a.txt")).unwrap()
    );
}

#[test]
fn a_cancelled_job_ends_as_cancelled_and_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big");
    fs::create_dir_all(&big).unwrap();
    // Noise, so that xz -9 needs far longer than the test waits.
    let mut state = 1u64;
    for index in 0..32 {
        let data: Vec<u8> = (0..1 << 20)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 56) as u8
            })
            .collect();
        fs::write(big.join(format!("{index}")), data).unwrap();
    }
    let archive = dir.path().join("big.tar.xz");
    let handle = Engine::new()
        .start(Request::Create(Create {
            archive: archive.clone(),
            sources: vec![big],
            format: None,
            level: Some(9),
            overwrite: false,
        }))
        .unwrap();
    // Wait until it is working, then cancel.
    let started = Instant::now();
    while !handle
        .events()
        .recv_timeout(Duration::from_secs(5))
        .is_some_and(|event| matches!(event, Event::EntryStarted { .. }))
    {
        assert!(started.elapsed() < Duration::from_secs(10), "no progress");
    }
    let cancelled = Instant::now();
    handle.cancel();
    let result = handle.wait();
    assert!(cancelled.elapsed() < Duration::from_secs(2));
    assert_eq!(result.status, Status::Cancelled, "{result:?}");
    let error = result.into_outcome().unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::Cancelled, "{error:#}");
    assert!(!archive.exists());
}
