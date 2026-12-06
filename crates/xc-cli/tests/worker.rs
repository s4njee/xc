//! The out-of-process worker (backlog API-9): every scenario gives the same
//! result in process and through `xc worker`; a crashing or hanging worker
//! becomes a typed error while this process carries on; both sides check
//! the protocol version.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use xc_core::ErrorKind;
use xc_core::archive::Format;
use xc_core::codec::Filter;
use xc_core::job::{
    Compress, Convert, Create, Decompress, Engine, Extract, JobHandle, JobResult, List, Open,
    Request, Status, Test,
};
use xc_core::progress::Event;
use xc_core::questions::{Answer, OnConflict, Options, QuestionKind, Resolution, Scope};
use xc_core::worker::{Limits, PROTOCOL, Worker};

const XC: &str = env!("CARGO_BIN_EXE_xc");

fn worker() -> Worker {
    Worker::new(XC).idle_timeout(Some(Duration::from_secs(30)))
}

/// Pseudo-random bytes that do not compress.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect()
}

/// The parts of a result that do not depend on where or how fast it ran.
fn comparable(mut result: JobResult, root: &Path) -> JobResult {
    result.duration = Duration::ZERO;
    result.ratio = result.ratio.map(|ratio| (ratio * 1e9).round() / 1e9);
    for path in &mut result.written {
        *path = path.strip_prefix(root).unwrap_or(path).to_owned();
    }
    let rebase = |text: &mut String| *text = text.replace(&root.display().to_string(), "<root>");
    if let Some(error) = &mut result.error {
        rebase(&mut error.message);
        error.archive = None;
        if let ErrorKind::Io { path, .. } = &mut error.kind {
            *path = None;
        }
    }
    for entry in result.failed.iter_mut().chain(&mut result.skipped) {
        rebase(&mut entry.reason.message);
    }
    result
}

/// Every operation's scenarios, with paths under `root`. Inputs are shared;
/// each side writes to its own `root`.
fn scenarios(inputs: &Path, root: &Path) -> Vec<(&'static str, Request)> {
    let out = |name: &str| root.join(name);
    let archive = inputs.join("tree.tar.gz");
    vec![
        (
            "create",
            Request::Create(Create {
                archive: out("tree.tar.xz"),
                sources: vec![inputs.join("tree")],
                format: None,
                level: None,
                overwrite: false,
            }),
        ),
        (
            "open",
            Request::Open(Open {
                archive: archive.clone(),
            }),
        ),
        (
            "list",
            Request::List(List {
                archive: archive.clone(),
                print_names: false,
            }),
        ),
        (
            "test",
            Request::Test(Test {
                archive: archive.clone(),
            }),
        ),
        (
            "extract",
            Request::Extract(Extract {
                archive: archive.clone(),
                destination: out("extracted"),
                conflicts: OnConflict::Fail,
                strip_components: 0,
                members: vec![],
                keep_going: false,
            }),
        ),
        (
            "extract again, partially",
            Request::Extract(Extract {
                archive: archive.clone(),
                destination: out("extracted"),
                conflicts: OnConflict::Fail,
                strip_components: 0,
                members: vec![],
                keep_going: true,
            }),
        ),
        (
            "convert",
            Request::Convert(Convert {
                archive: archive.clone(),
                output: out("tree.tar.zst"),
                format: None,
                level: None,
                overwrite: false,
            }),
        ),
        (
            "compress",
            Request::Compress(Compress {
                input: inputs.join("tree/a.txt"),
                output: out("a.txt.gz"),
                format: None,
                level: Some(9),
                overwrite: false,
            }),
        ),
        (
            "decompress",
            Request::Decompress(Decompress {
                input: out("a.txt.gz"),
                output: out("a.txt"),
                overwrite: false,
            }),
        ),
        (
            "a missing archive",
            Request::Open(Open {
                archive: inputs.join("missing.zip"),
            }),
        ),
        (
            "an existing output",
            Request::Compress(Compress {
                input: inputs.join("tree/a.txt"),
                output: out("a.txt.gz"),
                format: None,
                level: None,
                overwrite: false,
            }),
        ),
    ]
}

#[test]
fn every_scenario_gives_the_same_result_in_process_and_through_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = dir.path().join("inputs");
    let tree = inputs.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a.txt"), "alpha\n".repeat(5000)).unwrap();
    fs::write(tree.join("sub/b.bin"), noise(100_000, 7)).unwrap();
    Engine::new()
        .run(Request::Create(Create {
            archive: inputs.join("tree.tar.gz"),
            sources: vec![tree.clone()],
            format: None,
            level: None,
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();
    let (local_root, remote_root) = (dir.path().join("local"), dir.path().join("remote"));
    fs::create_dir(&local_root).unwrap();
    fs::create_dir(&remote_root).unwrap();
    let (engine, worker) = (Engine::new(), worker());
    let local = scenarios(&inputs, &local_root);
    let remote = scenarios(&inputs, &remote_root);
    for ((name, here), (_, there)) in local.into_iter().zip(remote) {
        let mut here = comparable(engine.run(here), &local_root);
        let mut there = comparable(worker.run(there), &remote_root);
        if name == "convert" {
            // Converting stages through a directory whose implied parents
            // get the current time, so the archive's size varies by a few
            // bytes from run to run, in process or not (CRT-5).
            for result in [&mut here, &mut there] {
                result.bytes_out = 0;
                result.ratio = None;
            }
        }
        assert_eq!(here, there, "{name}");
        if name.contains("partially") {
            assert_eq!(here.status, Status::Partial, "{name}: {here:?}");
        } else if name.starts_with('a') {
            assert_eq!(here.status, Status::Failed, "{name}: {here:?}");
        } else {
            assert_eq!(here.status, Status::Succeeded, "{name}: {here:?}");
        }
    }
    // Invalid requests are refused the same way, before anything starts.
    let invalid = Request::Create(Create {
        archive: remote_root.join("out.unknown"),
        sources: vec![tree],
        format: None,
        level: None,
        overwrite: false,
    });
    let error = worker.start(invalid).err().expect("refused");
    assert_eq!(error.kind(), &ErrorKind::InvalidRequest);
}

fn collect(handle: JobHandle, mut on_question: impl FnMut(&JobHandle, &Event)) -> JobResult {
    while let Some(event) = handle.events().recv() {
        on_question(&handle, &event);
    }
    handle.wait()
}

#[test]
fn questions_are_asked_and_answered_through_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a"), "new a").unwrap();
    let archive = dir.path().join("in.tar");
    Engine::new()
        .run(Request::Create(Create {
            archive: archive.clone(),
            sources: vec![source.join("a")],
            format: None,
            level: None,
            overwrite: false,
        }))
        .into_outcome()
        .unwrap();
    let strip = source
        .components()
        .filter(|part| matches!(part, std::path::Component::Normal(_)))
        .count();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("a"), "old a").unwrap();
    let request = Request::Extract(Extract {
        archive,
        destination: out.clone(),
        conflicts: OnConflict::Ask,
        strip_components: strip,
        members: vec![],
        keep_going: false,
    });
    let mut asked = 0;
    let result = collect(
        worker().start_with(request, Options::default()).unwrap(),
        |job, event| {
            let Event::Question(question) = event else {
                return;
            };
            asked += 1;
            let QuestionKind::Conflict(conflict) = &question.kind else {
                panic!("{question:?}")
            };
            assert_eq!(conflict.path, Path::new("a"));
            assert_eq!(conflict.keep_both_name, Path::new("a (1)"));
            // A wrong answer is refused here, as in process.
            let wrong = job.answer(question.id, Answer::Confirm { yes: true });
            assert_eq!(wrong.unwrap_err().kind(), &ErrorKind::InvalidRequest);
            job.answer(
                question.id,
                Answer::Conflict {
                    resolution: Resolution::KeepBoth,
                    scope: Scope::Item,
                },
            )
            .unwrap();
        },
    );
    assert_eq!(result.status, Status::Succeeded, "{result:?}");
    assert_eq!(asked, 1);
    assert_eq!(fs::read_to_string(out.join("a")).unwrap(), "old a");
    assert_eq!(fs::read_to_string(out.join("a (1)")).unwrap(), "new a");
}

fn big_create(dir: &Path) -> (Request, PathBuf) {
    let big = dir.join("big");
    fs::create_dir_all(&big).unwrap();
    for index in 0..32 {
        fs::write(big.join(format!("{index}")), noise(1 << 20, index)).unwrap();
    }
    let archive = dir.join("big.tar.xz");
    let request = Request::Create(Create {
        archive: archive.clone(),
        sources: vec![big],
        format: Some(Format::Tar(Filter::Xz)),
        level: Some(9),
        overwrite: false,
    });
    (request, archive)
}

#[test]
fn a_worker_job_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let (request, archive) = big_create(dir.path());
    let handle = worker().start(request).unwrap();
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
    assert!(cancelled.elapsed() < Duration::from_secs(3));
    assert_eq!(result.status, Status::Cancelled, "{result:?}");
    assert!(!archive.exists());
}

#[test]
fn a_worker_killed_by_its_cpu_limit_is_a_typed_crash() {
    let dir = tempfile::tempdir().unwrap();
    let (request, archive) = big_create(dir.path());
    let result = worker()
        .limits(Limits {
            cpu_seconds: Some(1),
            memory_bytes: None,
        })
        .run(request);
    assert_eq!(result.status, Status::Failed, "{result:?}");
    let error = result.error.unwrap();
    assert_eq!(
        error.kind,
        ErrorKind::WorkerCrashed {
            exit_code: None,
            signal: Some(libc::SIGXCPU)
        },
        "{error:?}"
    );
    assert_eq!(error.code(), "worker_crashed");
    assert!(!archive.exists());
}

#[test]
fn a_worker_over_its_memory_limit_fails_without_harming_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let (request, archive) = big_create(dir.path());
    // xz -9 needs about 674 MiB to compress.
    let result = worker()
        .limits(Limits {
            memory_bytes: Some(256 << 20),
            cpu_seconds: None,
        })
        .run(request);
    assert_ne!(result.status, Status::Succeeded, "{result:?}");
    assert!(!archive.exists());
}

#[test]
fn a_hanging_worker_times_out() {
    let dir = tempfile::tempdir().unwrap();
    // Opening a FIFO that nobody writes blocks forever.
    let fifo = dir.path().join("never");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let started = Instant::now();
    let result = Worker::new(XC)
        .idle_timeout(Some(Duration::from_millis(500)))
        .run(Request::Decompress(Decompress {
            input: fifo,
            output: dir.path().join("out"),
            overwrite: false,
        }));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(result.status, Status::Failed, "{result:?}");
    assert_eq!(result.error.unwrap().kind, ErrorKind::TimedOut);
}

#[test]
fn both_sides_check_the_protocol_version() {
    // The worker refuses a client that speaks another version.
    let mut child = Command::new(XC)
        .arg("worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        r#"{{"type":"hello","protocol":{}}}"#,
        PROTOCOL + 1
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let reply = String::from_utf8(output.stdout).unwrap();
    assert!(reply.starts_with(r#"{"type":"refused""#), "{reply}");
    assert!(reply.contains("not supported"), "{reply}");

    // The client refuses a worker that speaks another version.
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-worker");
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\nread hello\nprintf '%s\\n' '{{\"type\":\"hello\",\"protocol\":{},\"version\":\"9.9\"}}'\nsleep 5\n",
            PROTOCOL + 1
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let result = Worker::new(&fake)
        .args(Vec::<String>::new())
        .run(Request::Open(Open {
            archive: fake.clone(),
        }));
    assert_eq!(result.status, Status::Failed, "{result:?}");
    let error = result.error.unwrap();
    assert_eq!(
        error.kind,
        ErrorKind::HelperFailed {
            helper: "xc worker"
        }
    );
    assert!(error.message.contains("speaks protocol"), "{error}");

    // A worker program that is not there is a missing helper.
    let missing = Worker::new(dir.path().join("nothing-here"))
        .start(Request::Open(Open { archive: fake }))
        .err()
        .expect("no worker");
    assert!(matches!(missing.kind(), ErrorKind::HelperMissing { .. }));
}
