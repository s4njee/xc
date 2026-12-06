//! Job results (backlog API-7): what a job did, serializable, with partial
//! results that cannot pass for success and retries built from failures.

use std::fs;
use std::path::{Path, PathBuf};
use xc_core::ErrorKind;
use xc_core::diagnostics::Warning;
use xc_core::job::{Create, Engine, Extract, JobResult, List, Open, Outcome, Request, Status};
use xc_core::progress::{EntryOutcome, Event};
use xc_core::questions::OnConflict;

fn create(archive: &Path, sources: Vec<PathBuf>, overwrite: bool) -> Request {
    Request::Create(Create {
        archive: archive.to_owned(),
        sources,
        format: None,
        level: None,
        overwrite,
    })
}

fn extract(archive: &Path, destination: &Path, keep_going: bool) -> Request {
    Request::Extract(Extract {
        archive: archive.to_owned(),
        destination: destination.to_owned(),
        conflicts: OnConflict::Fail,
        strip_components: 0,
        members: vec![],
        keep_going,
    })
}

fn round_trips(result: &JobResult) {
    let json = serde_json::to_string(result).unwrap();
    let mut back: JobResult = serde_json::from_str(&json).unwrap();
    // JSON keeps the ratio to within a rounding step.
    match (back.ratio.take(), result.ratio) {
        (Some(got), Some(want)) => assert!((got - want).abs() <= want * 1e-12, "{json}"),
        (got, want) => assert_eq!(got, want),
    }
    let mut expected = result.clone();
    expected.ratio = None;
    assert_eq!(back, expected, "{json}");
}

#[test]
fn a_successful_create_reports_counts_bytes_and_what_it_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), "alpha\n".repeat(1000)).unwrap();
    fs::write(source.join("b"), "beta\n".repeat(1000)).unwrap();
    let archive = dir.path().join("out.tar.gz");

    let result = Engine::new().run(create(&archive, vec![source.clone()], false));
    assert_eq!(result.status, Status::Succeeded, "{result:?}");
    assert!(result.succeeded());
    assert_eq!(result.entries, 2);
    assert_eq!(result.bytes_in, 11_000);
    assert_eq!(result.bytes_out, fs::metadata(&archive).unwrap().len());
    let ratio = result.ratio.unwrap();
    assert!(ratio > 0.0 && ratio < 0.1, "{ratio}");
    assert_eq!(result.written, std::slice::from_ref(&archive));
    assert!(result.failed.is_empty() && result.skipped.is_empty());
    assert!(result.limitations.is_empty(), "tar keeps everything");
    assert!(result.error.is_none());
    round_trips(&result);

    // ZIP cannot keep owners or hard links, and says so.
    #[cfg(feature = "libarchive")]
    {
        use xc_core::archive::Format;
        use xc_core::capabilities::Attribute;
        use xc_core::job::Limitation;
        let zip = dir.path().join("out.zip");
        let result = Engine::new().run(create(&zip, vec![source], false));
        assert_eq!(result.status, Status::Succeeded, "{result:?}");
        for attribute in [Attribute::Owner, Attribute::Hardlinks] {
            assert!(
                result.limitations.contains(&Limitation::NotStored {
                    attribute,
                    format: Format::Zip
                }),
                "{:?}",
                result.limitations
            );
        }
        round_trips(&result);
    }
}

#[test]
fn a_partial_extraction_is_never_a_success_and_its_failures_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), "new a").unwrap();
    fs::write(source.join("b"), "new b").unwrap();
    let archive = dir.path().join("out.tar");
    let engine = Engine::new();
    engine
        .run(create(
            &archive,
            vec![source.join("a"), source.join("b")],
            false,
        ))
        .into_outcome()
        .unwrap();
    let Outcome::Listed { members } = engine
        .run(Request::List(List {
            archive: archive.clone(),
            print_names: false,
        }))
        .into_outcome()
        .unwrap()
    else {
        panic!("not a listing")
    };
    let name = |file: &str| {
        members
            .iter()
            .find(|member| member.path.ends_with(file))
            .unwrap()
            .path
            .clone()
    };
    let (a, b) = (name("a"), name("b"));

    // `a` is already there and the request does not replace files.
    let out = dir.path().join("out");
    fs::create_dir_all(out.join(&a).parent().unwrap()).unwrap();
    fs::write(out.join(&a), "old a").unwrap();

    let stopped = engine.run(extract(&archive, &out, false));
    assert_eq!(stopped.status, Status::Failed, "{stopped:?}");
    assert_eq!(stopped.error.as_ref().unwrap().kind, ErrorKind::Conflict);
    assert_eq!(stopped.error.as_ref().unwrap().member.as_ref(), Some(&a));
    assert!(stopped.outcome.is_none());

    let request = extract(&archive, &out, true);
    let handle = engine.start(request.clone()).unwrap();
    let events: Vec<Event> = std::iter::from_fn(|| handle.events().recv()).collect();
    let partial = handle.wait();
    assert_eq!(partial.status, Status::Partial, "{partial:?}");
    assert!(!partial.succeeded());
    assert_eq!(partial.entries, 1);
    assert_eq!(partial.outcome, Some(Outcome::Extracted { entries: 1 }));
    assert_eq!(partial.failed.len(), 1);
    assert_eq!(partial.failed[0].path, a);
    assert_eq!(partial.failed[0].reason.kind, ErrorKind::Conflict);
    assert_eq!(fs::read(out.join(&b)).unwrap(), b"new b");
    assert_eq!(fs::read(out.join(&a)).unwrap(), b"old a");
    assert!(events.iter().any(|event| matches!(
        event,
        Event::EntryFinished {
            outcome: EntryOutcome::Failed,
            ..
        }
    )));
    round_trips(&partial);
    let error = partial.clone().into_outcome().unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::Conflict);
    assert!(format!("{error:#}").starts_with("1 entry could not be processed"));

    // The retry asks for the failed member only. With the old file moved
    // away it succeeds.
    let retry = partial.retry(&request).expect("something to retry");
    let Request::Extract(again) = &retry else {
        panic!("not an extraction")
    };
    assert_eq!(again.members, std::slice::from_ref(&a));
    fs::remove_file(out.join(&a)).unwrap();
    let retried = engine.run(retry);
    assert_eq!(retried.status, Status::Succeeded, "{retried:?}");
    assert_eq!(retried.entries, 1);
    assert_eq!(fs::read(out.join(&a)).unwrap(), b"new a");
    assert_eq!(retried.retry(&request), None);
}

#[test]
fn failures_carry_a_report_and_retry_the_whole_request() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::new();

    let missing = Request::Open(Open {
        archive: dir.path().join("missing.zip"),
    });
    let result = engine.run(missing.clone());
    assert_eq!(result.status, Status::Failed);
    let report = result.error.clone().unwrap();
    assert!(matches!(report.kind, ErrorKind::Io { .. }), "{report:?}");
    assert!(report.message.contains("missing.zip"), "{report}");
    assert_eq!(result.retry(&missing), Some(missing));
    round_trips(&result);

    // A request that cannot start is a failed result too.
    let invalid = create(
        &dir.path().join("out.unknown"),
        vec![dir.path().into()],
        false,
    );
    let result = engine.run(invalid);
    assert_eq!(result.status, Status::Failed);
    assert_eq!(result.error.unwrap().kind, ErrorKind::InvalidRequest);
}

#[test]
fn warnings_are_kept_in_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), "alpha").unwrap();
    // Replacing an archive inside the tree being archived: the walk finds
    // the old archive and leaves it out.
    let archive = source.join("self.tar");
    fs::write(&archive, "old").unwrap();
    let result = Engine::new().run(create(&archive, vec![source], true));
    assert_eq!(result.status, Status::Succeeded, "{result:?}");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| matches!(warning, Warning::ArchiveContainsItself { .. })),
        "{:?}",
        result.warnings
    );
    round_trips(&result);
}
