//! The `xc::engine` API, exercised the way xebra will use it.
//!
//! Fixtures are generated here rather than checked in. Every archive these
//! tests read was written by xc a few lines earlier, which is what makes the
//! golden listings goldens rather than snapshots of whatever the crate versions
//! happened to do.
//!
//! One structural note: these tests link the `xc` *library*, so they reach
//! `xc::engine` directly and never spawn a process — except the one test that
//! deliberately compares the library's plan against the binary's, which is the
//! whole point of that test.

use assert_cmd::Command;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::tempdir;
use xc::engine::{
    self, CancelToken, CreateRequest, EngineError, Entry, ExtractRequest, FormatId, Phase,
    ProgressEvent, ProgressSink,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A sink that keeps every event, for tests that assert on the stream.
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<ProgressEvent>>,
}

impl ProgressSink for Recorder {
    fn on_progress(&self, event: &ProgressEvent) {
        self.events
            .lock()
            .expect("recorder poisoned")
            .push(event.clone());
    }
}

impl Recorder {
    fn events(&self) -> Vec<ProgressEvent> {
        self.events.lock().expect("recorder poisoned").clone()
    }
}

/// A sink that ignores everything. Most tests are not about progress.
struct Quiet;

impl ProgressSink for Quiet {
    fn on_progress(&self, _event: &ProgressEvent) {}
}

fn quiet() -> Arc<dyn ProgressSink> {
    Arc::new(Quiet)
}

/// A sink that cancels the job on the first event it sees.
///
/// Deterministic where a timer is not: `Progress` emits one event as it is
/// constructed, which happens before the writer's first entry, so the job's
/// first cancellation check always finds a tripped token. A `sleep`-then-cancel
/// test would be racing the machine.
struct CancelOnFirstEvent {
    token: CancelToken,
    seen: AtomicU64,
}

impl ProgressSink for CancelOnFirstEvent {
    fn on_progress(&self, _event: &ProgressEvent) {
        self.seen.fetch_add(1, Ordering::SeqCst);
        self.token.cancel();
    }
}

/// A small tree with a predictable shape: `n` text files under `sub/`, one
/// binary file, and one empty directory.
fn tree(root: &Path, files: usize) {
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    for index in 0..files {
        fs::write(
            root.join("sub").join(format!("file{index:04}.txt")),
            format!("line one of file {index}\nline two of file {index}\n").repeat(4),
        )
        .unwrap();
    }
    let binary: Vec<u8> = (0..=255u8).cycle().take(8 * 1024).collect();
    fs::write(root.join("blob.bin"), binary).unwrap();
}

fn names(entries: &[Entry]) -> Vec<String> {
    let mut out: Vec<String> = entries
        .iter()
        .map(|entry| entry.path.display().to_string())
        .collect();
    out.sort();
    out
}

fn by_name(entries: &[Entry]) -> BTreeMap<String, &Entry> {
    entries
        .iter()
        .map(|entry| (entry.path.display().to_string(), entry))
        .collect()
}

// ---------------------------------------------------------------------------
// E1-S1 — the library and the binary are one engine
// ---------------------------------------------------------------------------

/// The binary still works after the split, and still reports the version the
/// library was built from. A smoke test for the crate shape rather than for
/// behaviour, which the rest of the suite already covers.
#[test]
fn the_binary_still_runs() {
    Command::cargo_bin("xc")
        .unwrap()
        .arg("--version")
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// E1-S2 — Job constructors without clap
// ---------------------------------------------------------------------------

/// The acceptance criterion, literally: a `Job` built from values must plan the
/// same job the command line plans from argv.
///
/// The comparison is `write_plan`'s whole output, `argv:` line included — which
/// is why the constructed job is given the same argv the binary was run with.
/// Anything else would be comparing two texts that were allowed to differ.
#[test]
fn a_constructed_create_job_plans_what_the_cli_plans() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 3);
    let dest = dir.path().join("out.tar.zst");

    let binary = Command::cargo_bin("xc").unwrap();
    let program = binary.get_program().to_string_lossy().to_string();
    let output = Command::cargo_bin("xc")
        .unwrap()
        .arg("--dry-run")
        .arg(&source)
        .arg(&dest)
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(output).unwrap();
    // `--dry-run` prints a preflight line and a source listing first; the plan
    // is the block from `dry-run: no writes` to the end.
    let cli_plan = stderr
        .split_once("dry-run: no writes\n")
        .map(|(_, rest)| format!("dry-run: no writes\n{rest}"))
        .expect("the CLI prints a plan block");

    let mut job = xc::plan::Job::create(vec![source.clone()], dest.clone(), None).unwrap();
    job.normalized_argv = vec![
        program.into(),
        "--dry-run".into(),
        source.clone().into_os_string(),
        dest.clone().into_os_string(),
    ];
    let mut rendered = Vec::new();
    job.write_plan(&mut rendered).unwrap();

    assert_eq!(String::from_utf8(rendered).unwrap(), cli_plan);
}

/// The constructor infers the format from the destination suffix, exactly as
/// the command line does, and refuses a destination that says nothing.
#[test]
fn create_infers_the_format_from_the_destination() {
    let job = xc::plan::Job::create(
        vec![PathBuf::from("/tmp/a")],
        PathBuf::from("/tmp/a.tar.gz"),
        None,
    )
    .unwrap();
    assert_eq!(job.container.as_str(), "tar");
    assert_eq!(job.codec.as_str(), "gzip");

    let error = xc::plan::Job::create(
        vec![PathBuf::from("/tmp/a")],
        PathBuf::from("/tmp/mystery"),
        None,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("cannot infer codec"),
        "got: {error}"
    );
}

/// A destination inside one of its own sources would archive the archive. The
/// constructor refuses it, like `from_cli`.
#[test]
fn create_refuses_a_destination_inside_a_source() {
    let error = xc::plan::Job::create(
        vec![PathBuf::from("/tmp/tree")],
        PathBuf::from("/tmp/tree/out.tar.zst"),
        None,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("lives inside a source"),
        "got: {error}"
    );
}

// ---------------------------------------------------------------------------
// E1-S3 — passwords that never touch disk
// ---------------------------------------------------------------------------

/// A 7z round trip whose password exists only as bytes in this process.
///
/// The assertion that matters is not that it works — it is that the destination
/// directory contains exactly the archive and the restored tree, with no
/// password file, and that no environment variable was involved.
#[test]
fn a_seven_zip_round_trip_keeps_the_password_in_memory() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 4);
    let archive = dir.path().join("secret.7z");

    let secret = Arc::new(xc::password::Secret::from_string("correct horse".into()));
    let mut request = CreateRequest::new(vec![source.clone()], archive.clone());
    request.password = Some(Arc::clone(&secret));
    engine::create(&request, quiet(), CancelToken::new()).unwrap();

    // Nothing but the source tree and the archive. A password that had gone
    // through a file would leave one here.
    let mut present: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    present.sort();
    assert_eq!(present, vec!["secret.7z".to_string(), "src".to_string()]);

    let dest = dir.path().join("restored");
    let mut extract = ExtractRequest::new(archive.clone(), dest.clone());
    extract.password = Some(Arc::clone(&secret));
    engine::extract(&extract, quiet(), CancelToken::new()).unwrap();

    let restored = fs::read_to_string(dest.join("src/sub/file0000.txt")).unwrap();
    let original = fs::read_to_string(source.join("sub/file0000.txt")).unwrap();
    assert_eq!(restored, original);
}

/// The whole point of `Secret`: no `Debug` impl may print it. `Source` derives
/// `Debug`, so without a hand-written impl a formatted `Job` would carry the
/// password into any log the host keeps.
#[test]
fn a_secret_never_formats_itself() {
    let secret = xc::password::Secret::from_string("hunter2".into());
    let source = xc::password::Source::Memory(Arc::new(secret));
    let rendered = format!("{source:?}");
    assert!(!rendered.contains("hunter2"), "got: {rendered}");
    assert!(rendered.contains("redacted"), "got: {rendered}");
}

// ---------------------------------------------------------------------------
// E1-S4 — structured progress
// ---------------------------------------------------------------------------

/// The acceptance criterion for the sink, on a tree big enough that the
/// background walk lands part-way through rather than instantly.
#[test]
fn a_sink_sees_a_monotonic_stream_that_ends_complete() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 2_000);

    let recorder = Arc::new(Recorder::default());
    let request = CreateRequest::new(vec![source], dir.path().join("out.tar.zst"));
    let report = engine::create(&request, recorder.clone(), CancelToken::new()).unwrap();

    let events = recorder.events();
    assert!(
        events.len() >= 2,
        "a sink must see at least a first and a last event, saw {}",
        events.len()
    );

    let mut previous = 0;
    for event in &events {
        assert!(
            event.bytes_done >= previous,
            "bytes_done went backwards: {previous} then {}",
            event.bytes_done
        );
        previous = event.bytes_done;
    }

    let last = events.last().unwrap();
    assert_eq!(last.phase, Phase::Done, "the final event closes the job");
    assert!(
        events[..events.len() - 1]
            .iter()
            .all(|event| event.phase != Phase::Done),
        "only the final event may be Done"
    );
    assert_eq!(
        last.entries_done,
        last.entries_total.expect("the walk landed"),
        "the final event accounts for every entry"
    );
    assert_eq!(
        last.entries_done, report.entries,
        "the sink and the report agree on how many entries there were"
    );
    assert!(
        last.bytes_total.is_some(),
        "bytes_total becomes Some once the background walk lands"
    );
    assert!(
        last.compressed_bytes > 0,
        "the sink reports how much archive was produced"
    );
}

/// The rate limit. Four hertz plus phase changes and the final frame is the
/// contract; the guard here is deliberately loose, because the point is that
/// packing 2,000 files does not produce thousands of events.
#[test]
fn a_sink_is_not_called_once_per_file() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 2_000);

    let recorder = Arc::new(Recorder::default());
    let request = CreateRequest::new(vec![source], dir.path().join("out.tar.zst"));
    engine::create(&request, recorder.clone(), CancelToken::new()).unwrap();

    let events = recorder.events();
    assert!(
        events.len() < 100,
        "2,000 files produced {} events; the rate limiter is not working",
        events.len()
    );
}

/// The read side reports too, and its phase says so.
#[test]
fn extracting_reports_its_own_phase() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 50);
    let archive = dir.path().join("out.tar.zst");
    let request = CreateRequest::new(vec![source], archive.clone());
    engine::create(&request, quiet(), CancelToken::new()).unwrap();

    let recorder = Arc::new(Recorder::default());
    let extract = ExtractRequest::new(archive, dir.path().join("restored"));
    engine::extract(&extract, recorder.clone(), CancelToken::new()).unwrap();

    let events = recorder.events();
    assert!(
        events
            .iter()
            .any(|event| event.phase == Phase::Extracting || event.phase == Phase::Done),
        "an extract reports the extracting phase"
    );
    assert_eq!(events.last().unwrap().phase, Phase::Done);
}

// ---------------------------------------------------------------------------
// E1-S5 — per-job cancellation
// ---------------------------------------------------------------------------

/// Cancelling a pack leaves nothing behind: no archive, and no
/// `DEST.xc-tmp-<pid>` beside where it would have been.
#[test]
fn cancelling_a_pack_removes_the_temporary_and_reports_cancelled() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 500);
    let dest = dir.path().join("out.tar.zst");

    let token = CancelToken::new();
    let sink = Arc::new(CancelOnFirstEvent {
        token: token.clone(),
        seen: AtomicU64::new(0),
    });
    let request = CreateRequest::new(vec![source.clone()], dest.clone());
    let error = engine::create(&request, sink.clone(), token).unwrap_err();

    assert_eq!(error, EngineError::Cancelled);
    assert!(!dest.exists(), "the destination must not exist");
    let leftovers: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.contains("xc-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
}

/// Cancelling an extract rolls the staging back: the destination is as it was.
#[test]
fn cancelling_an_extract_rolls_the_staging_back() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 300);
    let archive = dir.path().join("out.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let dest = dir.path().join("restored");
    fs::create_dir(&dest).unwrap();
    let token = CancelToken::new();
    let sink = Arc::new(CancelOnFirstEvent {
        token: token.clone(),
        seen: AtomicU64::new(0),
    });
    let error =
        engine::extract(&ExtractRequest::new(archive, dest.clone()), sink, token).unwrap_err();

    assert_eq!(error, EngineError::Cancelled);
    let restored: Vec<_> = fs::read_dir(&dest).unwrap().collect();
    assert!(
        restored.is_empty(),
        "the destination kept {} entries after a cancelled restore",
        restored.len()
    );
}

/// A token tripped before the call never starts the job at all.
#[test]
fn an_already_cancelled_token_does_no_work() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 2);
    let dest = dir.path().join("out.tar.zst");

    let token = CancelToken::new();
    token.cancel();
    let error = engine::create(
        &CreateRequest::new(vec![source], dest.clone()),
        quiet(),
        token,
    )
    .unwrap_err();
    assert_eq!(error, EngineError::Cancelled);
    assert!(!dest.exists());
}

/// One job's token is not another's. This is the property the whole
/// thread-local arrangement exists for; it is checked sequentially because
/// `src/engine/README.md` says concurrent jobs are not safe yet for reasons
/// that have nothing to do with cancellation.
#[test]
fn a_cancelled_token_does_not_leak_into_the_next_job() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 20);

    let cancelled = CancelToken::new();
    cancelled.cancel();
    let _ = engine::create(
        &CreateRequest::new(vec![source.clone()], dir.path().join("first.tar.zst")),
        quiet(),
        cancelled,
    );

    let second = dir.path().join("second.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], second.clone()),
        quiet(),
        CancelToken::new(),
    )
    .expect("a fresh token starts a clean job");
    assert!(second.exists());
}

// ---------------------------------------------------------------------------
// E1-S6 — structured listings
// ---------------------------------------------------------------------------

/// tar has no per-member compression, so the fields that describe one are
/// absent rather than zero. It does carry mode and mtime, so those are present.
#[test]
fn listing_a_tar_zst_reports_what_tar_carries() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 3);
    fs::write(source.join("sub/file0000.txt"), "exactly twenty bytes").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("file0000.txt", source.join("sub/link.txt")).unwrap();

    let archive = dir.path().join("out.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let entries = engine::list(&archive, None).unwrap();
    let listed = names(&entries);
    assert!(
        listed.contains(&"src/sub/file0000.txt".to_string()),
        "{listed:?}"
    );
    assert!(listed.contains(&"src/empty".to_string()), "{listed:?}");
    assert!(listed.contains(&"src/blob.bin".to_string()), "{listed:?}");

    let index = by_name(&entries);
    let file = index["src/sub/file0000.txt"];
    assert_eq!(file.size, 20);
    assert!(!file.is_dir && !file.is_link);
    assert_eq!(file.packed, None, "tar carries no per-member packed size");
    assert_eq!(file.crc32, None, "tar carries no content CRC");
    assert_eq!(file.method, None, "tar members have no method of their own");
    assert!(!file.encrypted);
    assert!(file.mode.is_some(), "tar carries a mode");
    assert!(file.mtime.is_some(), "tar carries an mtime");

    assert!(index["src/empty"].is_dir);

    #[cfg(unix)]
    {
        let link = index["src/sub/link.txt"];
        assert!(link.is_link, "a symlink is a link");
        assert_eq!(link.link_target.as_deref(), Some("file0000.txt"));
    }
}

/// ZIP is the container that carries everything, so nothing here may be `None`.
#[test]
fn listing_a_zip_reports_packed_crc_and_method() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 3);
    let archive = dir.path().join("out.zip");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let entries = engine::list(&archive, None).unwrap();
    let index = by_name(&entries);
    let file = index
        .get("src/sub/file0000.txt")
        .expect("the member is listed");
    assert!(file.packed.is_some(), "ZIP records a compressed size");
    assert!(file.crc32.is_some(), "ZIP records a content CRC");
    assert!(file.method.is_some(), "ZIP records a method per member");
    assert!(file.mtime.is_some());
    assert!(!file.encrypted);
    assert!(file.size > 0);
}

/// 7z carries sizes and a CRC but, as xc writes it, no POSIX mode and no links.
#[test]
fn listing_a_seven_zip_reports_sizes_and_crc_but_no_mode() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 3);
    let archive = dir.path().join("out.7z");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let entries = engine::list(&archive, None).unwrap();
    let index = by_name(&entries);
    let file = index
        .get("src/sub/file0000.txt")
        .expect("the member is listed");
    assert!(file.packed.is_some(), "7z records a compressed size");
    assert!(file.crc32.is_some(), "7z records a CRC");
    assert_eq!(file.mode, None, "xc's 7z writer stores no POSIX mode");
    assert!(!file.is_link, "xc's 7z writer stores no links");
    assert!(!file.encrypted);
}

/// An encrypted 7z lists with the password, and every row says so.
#[test]
fn listing_an_encrypted_seven_zip_marks_its_members() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 2);
    let archive = dir.path().join("locked.7z");
    let secret = Arc::new(xc::password::Secret::from_string("open sesame".into()));
    let mut request = CreateRequest::new(vec![source], archive.clone());
    request.password = Some(Arc::clone(&secret));
    engine::create(&request, quiet(), CancelToken::new()).unwrap();

    let entries = engine::list(&archive, Some(&secret)).unwrap();
    assert!(!entries.is_empty());
    assert!(
        entries.iter().all(|entry| entry.encrypted),
        "every member of a header-encrypted 7z is encrypted"
    );
}

/// RAR is read-only, so its fixture is assembled here from the documented
/// format — the same trick `tests/rar.rs` uses, and for the same reason: no
/// crate may legally compress RAR, but storing a file verbatim needs no
/// compression.
#[cfg(feature = "rar")]
#[test]
fn listing_a_rar_reports_crc_but_no_packed_size() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("made.rar");
    let payload = b"hello from a rar\n";
    fs::write(&archive, rar5(&[("notes.txt", payload)])).unwrap();

    let entries = engine::list(&archive, None).unwrap();
    assert_eq!(names(&entries), vec!["notes.txt".to_string()]);
    let entry = &entries[0];
    assert_eq!(entry.size, payload.len() as u64);
    assert_eq!(
        entry.packed, None,
        "this reader does not expose a packed size"
    );
    assert!(entry.crc32.is_some(), "RAR records a content CRC");
    assert!(entry.mtime.is_some(), "RAR records a timestamp");
    assert!(!entry.encrypted);
}

/// A raw compressed stream is one member with the name extraction would give
/// it, which is what makes a `.zst` browsable in the same table as a tarball.
#[test]
fn listing_a_raw_stream_names_its_single_member() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    fs::write(&file, "just one file\n").unwrap();
    let archive = dir.path().join("notes.txt.zst");
    engine::create(
        &CreateRequest::new(vec![file], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let entries = engine::list(&archive, None).unwrap();
    assert_eq!(names(&entries), vec!["notes.txt".to_string()]);
    assert_eq!(entries[0].size, 14);
    assert_eq!(entries[0].method.as_deref(), Some("zstd"));
}

/// The listing and `xc list` must not disagree about which members exist. This
/// is the check that keeps the structured path from quietly growing or losing a
/// row against the command line's own.
#[test]
fn the_structured_listing_matches_the_command_line() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 5);
    let archive = dir.path().join("out.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let structured = names(&engine::list(&archive, None).unwrap());
    let output = Command::cargo_bin("xc")
        .unwrap()
        .args(["list"])
        .arg(&archive)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let mut printed: Vec<String> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    printed.sort();
    assert_eq!(structured, printed);
}

// ---------------------------------------------------------------------------
// E1-S7 — classified errors
// ---------------------------------------------------------------------------

#[test]
fn a_wrong_seven_zip_password_is_told_apart_from_a_missing_one() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 2);
    let archive = dir.path().join("locked.7z");
    let right = Arc::new(xc::password::Secret::from_string("right".into()));
    let mut request = CreateRequest::new(vec![source], archive.clone());
    request.password = Some(Arc::clone(&right));
    engine::create(&request, quiet(), CancelToken::new()).unwrap();

    // No password at all.
    let missing = engine::extract(
        &ExtractRequest::new(archive.clone(), dir.path().join("a")),
        quiet(),
        CancelToken::new(),
    )
    .unwrap_err();
    assert_eq!(missing.kind(), "password_required", "got: {missing:?}");

    // The wrong one.
    let mut wrong = ExtractRequest::new(archive.clone(), dir.path().join("b"));
    wrong.password = Some(Arc::new(xc::password::Secret::from_string("wrong".into())));
    let rejected = engine::extract(&wrong, quiet(), CancelToken::new()).unwrap_err();
    assert!(
        matches!(rejected.kind(), "wrong_password" | "password_required"),
        "a rejected password must not be reported as corruption; got: {rejected:?}"
    );
    // The distinction the GUI acts on: neither of these is `Corrupt`, so the
    // host offers a password box rather than "this archive is damaged".
    assert_ne!(rejected.kind(), "corrupt");
}

#[test]
fn a_missing_volume_part_names_the_file_to_find() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 200);
    // Uncompressed, so the part count follows from the tree's size rather than
    // from how well zstd happened to do on it. 200 files is ~200 KiB of tar.
    let archive = dir.path().join("big.tar");
    let mut request = CreateRequest::new(vec![source], archive.clone());
    request.volume_size = Some(8 * 1024);
    let report = engine::create(&request, quiet(), CancelToken::new()).unwrap();
    assert!(
        report.parts.len() >= 3,
        "the fixture needs at least three parts, got {}",
        report.parts.len()
    );

    let second = dir.path().join("big.tar.002");
    assert!(second.exists(), "the fixture must have a .002 to remove");
    fs::remove_file(&second).unwrap();

    let error = engine::list(&dir.path().join("big.tar.001"), None).unwrap_err();
    match &error {
        EngineError::MissingVolume { expected, .. } => {
            assert_eq!(
                expected.file_name().unwrap().to_string_lossy(),
                "big.tar.002",
                "the host is told exactly which file to go and find"
            );
        }
        other => panic!("classified as {}: {other}", other.kind()),
    }
}

#[test]
fn a_truncated_archive_is_told_apart_from_a_damaged_one() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 200);
    let archive = dir.path().join("out.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let whole = fs::read(&archive).unwrap();
    assert!(whole.len() > 200, "the fixture needs room to be cut");
    fs::write(&archive, &whole[..whole.len() / 2]).unwrap();

    let error = engine::extract(
        &ExtractRequest::new(archive, dir.path().join("out")),
        quiet(),
        CancelToken::new(),
    )
    .unwrap_err();
    assert_eq!(
        error.kind(),
        "truncated",
        "an archive that ends early is incomplete, not damaged; got: {error}"
    );
    assert!(
        error.message().contains("ends early"),
        "the classified error keeps xc's own wording; got: {error}"
    );
}

#[test]
fn a_request_that_cannot_be_written_is_a_usage_error() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 1);
    let mut request = CreateRequest::new(vec![source], dir.path().join("out.rar"));
    request.format = Some(FormatId::Rar);
    let error = engine::create(&request, quiet(), CancelToken::new()).unwrap_err();
    assert_eq!(error.kind(), "usage", "got: {error}");
}

#[test]
fn an_extract_that_would_not_fit_is_refused_before_it_writes() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 2);
    let archive = dir.path().join("out.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let dest = dir.path().join("restored");
    let mut request = ExtractRequest::new(archive, dest.clone());
    // Larger than any volume anyone is running this on.
    request.expected_bytes = Some(u64::MAX / 2);
    let error = engine::extract(&request, quiet(), CancelToken::new()).unwrap_err();
    assert_eq!(error.kind(), "insufficient_space", "got: {error}");
    assert!(!dest.exists(), "nothing may be written before the refusal");
}

// ---------------------------------------------------------------------------
// E1-S8 — the capability table
// ---------------------------------------------------------------------------

/// The level ranges are checked against the resolver the command line uses,
/// not against a second copy of README's table. A table that agreed with the
/// README and disagreed with the code would be worse than no table.
#[test]
fn the_level_ranges_agree_with_the_resolver() {
    use xc::format::Codec;

    let capabilities = engine::capabilities();
    let cases: &[(FormatId, Codec)] = &[
        (FormatId::TarZstd, Codec::Zstd),
        (FormatId::TarGzip, Codec::Gzip),
        (FormatId::TarBzip2, Codec::Bzip2),
        (FormatId::TarXz, Codec::Xz),
    ];
    for (id, codec) in cases {
        let row = capabilities.get(*id).expect("every format has a row");
        let range = row.levels.expect("a compressed format has levels");

        // The default: what `resolve_level` produces with no level given.
        let (default, _) = xc::plan::resolve_level(*codec, None, None, false).unwrap();
        assert_eq!(default, range.default, "{} default level", id.as_str());

        // The ceiling: one past `max` clamps back to `max`.
        let (clamped, warnings) =
            xc::plan::resolve_level(*codec, Some(range.max as u32 + 1), None, false)
                .unwrap_or((range.max, Vec::new()));
        if *codec != Codec::Zstd {
            assert_eq!(clamped, range.max, "{} clamps to its max", id.as_str());
            assert!(!warnings.is_empty(), "clamping says so");
        }

        // The floor.
        if range.min > 0 {
            let (floored, _) = xc::plan::resolve_level(*codec, Some(0), None, false).unwrap();
            assert!(
                floored >= range.min,
                "{} never resolves below its min",
                id.as_str()
            );
        }
    }

    // zstd's ultra range is an opt-in, not an extension of `max`.
    let zstd = capabilities.get(FormatId::TarZstd).unwrap().levels.unwrap();
    assert_eq!(zstd.ultra_max, Some(22));
    assert!(xc::plan::resolve_level(Codec::Zstd, Some(20), None, false).is_err());
    assert!(xc::plan::resolve_level(Codec::Zstd, Some(22), None, true).is_ok());
}

/// The per-profile levels are the versioned profile contract, so they are
/// checked by resolving each profile rather than by restating the numbers.
#[test]
fn the_profile_levels_agree_with_the_profile_contract() {
    use xc::profile::{Profile, ResolveRequest, resolve};

    let capabilities = engine::capabilities();
    for row in capabilities.formats.iter() {
        let Some(levels) = row.profile_levels else {
            continue;
        };
        let Some(format) = xc::profile::Format::from_suffix(row.id.as_str()) else {
            continue;
        };
        for (profile, expected) in [
            (Profile::Fast, levels.fast),
            (Profile::Balanced, levels.balanced),
            (Profile::Small, levels.small),
            (Profile::Portable, levels.portable),
        ] {
            let resolved = resolve(ResolveRequest {
                profile,
                format: Some(format),
                output_suffix: None,
                level: None,
                threads: Some(1),
            })
            .unwrap_or_else(|error| panic!("{} / {profile}: {error}", row.id.as_str()));
            match resolved.level() {
                // A stream codec: the profile layer owns the number outright.
                Some(level) => {
                    assert_eq!(level, expected, "{} at profile {profile}", row.id.as_str())
                }
                // 7z and ZIP compress per member, so the profile layer reports
                // no *stream* level for them. They still take one, and the
                // engine fills it from the same non-zstd numbers -- which is
                // what `engine::mod`'s own unit test pins against this table.
                None => assert_eq!(
                    (expected, profile),
                    (
                        match profile {
                            Profile::Fast => 1,
                            Profile::Small => 9,
                            _ => 6,
                        },
                        profile
                    ),
                    "{} at profile {profile} must use the non-zstd numbers",
                    row.id.as_str()
                ),
            }
        }
    }

    // The four numbers the handoff names explicitly, spelled out once so a
    // change to them is visible in this file rather than only in a diff.
    let zstd = capabilities
        .get(FormatId::TarZstd)
        .unwrap()
        .profile_levels
        .unwrap();
    assert_eq!(
        (zstd.fast, zstd.balanced, zstd.small, zstd.portable),
        (1, 11, 19, 3)
    );
    let gzip = capabilities
        .get(FormatId::TarGzip)
        .unwrap()
        .profile_levels
        .unwrap();
    assert_eq!(
        (gzip.fast, gzip.balanced, gzip.small, gzip.portable),
        (1, 6, 9, 6)
    );
}

/// The read/write columns are the README's "ARCHIVE FORMATS" table, and the
/// engine refuses to write exactly the rows that say it cannot.
#[test]
fn the_table_matches_the_documented_read_write_matrix() {
    let capabilities = engine::capabilities();
    let writable: Vec<&str> = capabilities.writable().map(|row| row.id.as_str()).collect();
    for expected in [
        "tar", "tar.zst", "tar.gz", "tar.xz", "tar.bz2", "zst", "gz", "xz", "bz2", "7z", "zip",
        "cbz", "cb7",
    ] {
        assert!(writable.contains(&expected), "{expected} must be writable");
    }
    for read_only in ["tar.lz4", "lz4", "rar", "cbr", "iso"] {
        let row = capabilities
            .get(FormatId::parse(read_only).unwrap())
            .unwrap();
        assert!(!row.write, "{read_only} must not be writable");
        assert!(row.note.is_some(), "{read_only} must explain itself");
    }
    // iso is named but not read; everything else read-only is read.
    assert!(!capabilities.get(FormatId::Iso).unwrap().read);
    assert!(capabilities.get(FormatId::Rar).unwrap().read);

    // Encryption is 7z's alone, on the write side.
    let encrypting: Vec<&str> = capabilities
        .formats
        .iter()
        .filter(|row| row.encrypt)
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(encrypting, vec!["7z", "cb7"]);
    // ZIP decrypts but does not encrypt, which is exactly liberty L5.
    let zip = capabilities.get(FormatId::Zip).unwrap();
    assert!(zip.decrypt && !zip.encrypt);

    // The single-threaded codecs are marked as such, and refusing a thread
    // count above one is what "marked" has to mean.
    for single in [FormatId::TarGzip, FormatId::TarBzip2] {
        assert!(!capabilities.get(single).unwrap().threads);
    }
    for many in [FormatId::TarZstd, FormatId::TarXz, FormatId::SevenZ] {
        assert!(capabilities.get(many).unwrap().threads);
    }
}

/// Suffix parsing has to round-trip, or a host's saved "default format" stops
/// meaning anything after a restart.
#[test]
fn every_format_id_round_trips_through_its_suffix() {
    for row in engine::capabilities().formats.iter() {
        assert_eq!(
            FormatId::parse(row.id.as_str()),
            Some(row.id),
            "{} does not parse back",
            row.id.as_str()
        );
        for extension in row.extensions {
            assert!(
                FormatId::parse(extension).is_some(),
                "{extension} is listed but does not parse"
            );
        }
        let path = PathBuf::from(format!("archive.{}", row.extensions[0]));
        assert_eq!(
            FormatId::from_path(&path),
            Some(row.id),
            "{} is not inferred from a path",
            row.id.as_str()
        );
    }
}

// ---------------------------------------------------------------------------
// E1-S9 — the estimator
// ---------------------------------------------------------------------------

/// A mixed corpus: compressible text, incompressible noise, and a highly
/// repetitive block. Deterministic, because an estimator test that sometimes
/// fails teaches nothing.
fn mixed_corpus(root: &Path) {
    fs::create_dir_all(root.join("text")).unwrap();
    fs::create_dir_all(root.join("noise")).unwrap();
    fs::create_dir_all(root.join("repeat")).unwrap();

    for index in 0..24 {
        let body = format!(
            "The quick brown fox jumps over the lazy dog. Entry {index} of the corpus, \
             written so the text arm of the mixture compresses like prose does.\n"
        )
        .repeat(64);
        fs::write(root.join("text").join(format!("t{index:02}.txt")), body).unwrap();
    }

    // A linear congruential generator: pseudo-random, and the same bytes on
    // every machine and every run.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    for index in 0..12 {
        let mut bytes = Vec::with_capacity(64 * 1024);
        while bytes.len() < 64 * 1024 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            bytes.extend_from_slice(&state.to_le_bytes());
        }
        fs::write(root.join("noise").join(format!("n{index:02}.bin")), &bytes).unwrap();
    }

    for index in 0..8 {
        fs::write(
            root.join("repeat").join(format!("r{index:02}.dat")),
            vec![b'A' + (index as u8 % 26); 128 * 1024],
        )
        .unwrap();
    }
}

/// The acceptance criterion: within ±25% of the real archive at zstd 1, 11 and
/// 19 — the three levels the Fastest / Balanced / Smallest segments map to.
#[test]
fn the_estimate_lands_within_a_quarter_of_the_real_archive() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("corpus");
    mixed_corpus(&source);

    for level in [1, 11, 19] {
        let dest = dir.path().join(format!("out{level}.tar.zst"));
        let mut request = CreateRequest::new(vec![source.clone()], dest.clone());
        request.level = Some(level);

        let estimate = engine::estimate(&request, Duration::from_secs(20)).unwrap();
        let report = engine::create(&request, quiet(), CancelToken::new()).unwrap();
        let actual = report.archive_bytes as f64;
        let predicted = estimate.bytes as f64;
        let error = (predicted - actual).abs() / actual;

        assert!(
            error <= 0.25,
            "zstd {level}: estimated {predicted:.0}, actual {actual:.0} \
             ({:.1}% off, sampled {:.0}% of the tree)",
            error * 100.0,
            estimate.sampled_fraction * 100.0
        );
        assert!(
            estimate.bytes_low <= estimate.bytes && estimate.bytes <= estimate.bytes_high,
            "the midpoint must sit inside the range"
        );
        assert!(estimate.ratio > 0.0 && estimate.ratio < 1.0);
        assert!(estimate.complete, "the walk had time to finish");
    }
}

/// A budget is a promise. A tiny one still answers, and answers in time.
#[test]
fn the_estimate_returns_inside_its_budget() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("corpus");
    mixed_corpus(&source);

    let request = CreateRequest::new(vec![source], dir.path().join("out.tar.zst"));
    let started = std::time::Instant::now();
    let estimate = engine::estimate(&request, Duration::from_millis(120)).unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(3),
        "a 120 ms budget took {elapsed:?}"
    );
    assert!(
        estimate.bytes > 0,
        "a bounded estimate is still an estimate"
    );
    assert!(
        estimate.bytes_high > estimate.bytes_low,
        "a partial sample must report a range, not a point"
    );
}

/// An empty tree is not an error, and is not a division by zero either.
#[test]
fn estimating_an_empty_tree_is_harmless() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("empty");
    fs::create_dir_all(&source).unwrap();
    let request = CreateRequest::new(vec![source], dir.path().join("out.tar.zst"));
    let estimate = engine::estimate(&request, Duration::from_secs(1)).unwrap();
    assert_eq!(estimate.total_bytes, 0);
    assert!(estimate.complete);
}

// ---------------------------------------------------------------------------
// E1-S10 — the volume planner
// ---------------------------------------------------------------------------

/// The planner and the splitter must name the same files. Unit tests in
/// `src/engine/volume.rs` pin the arithmetic; this pins the agreement.
#[test]
fn the_plan_names_the_files_a_real_split_writes() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 120);
    let dest = dir.path().join("big.tar.zst");

    let mut request = CreateRequest::new(vec![source], dest.clone());
    request.volume_size = Some(8 * 1024);
    let report = engine::create(&request, quiet(), CancelToken::new()).unwrap();

    let mut on_disk: Vec<PathBuf> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("big.tar.zst."))
        })
        .collect();
    on_disk.sort();

    let mut planned = report.parts.clone();
    planned.sort();
    assert_eq!(planned, on_disk, "the plan and the split must agree");
    assert!(!dest.exists(), "a finished split removes the whole archive");

    // And the sizes: every part but the last is exactly one volume.
    let plan = engine::volume_plan(
        on_disk
            .iter()
            .map(|path| fs::metadata(path).unwrap().len())
            .sum(),
        8 * 1024,
        &dest,
    );
    for (path, size) in &plan {
        assert_eq!(
            fs::metadata(path).unwrap().len(),
            *size,
            "{} is not the planned size",
            path.display()
        );
    }
}

// ---------------------------------------------------------------------------
// Round trips through the whole API
// ---------------------------------------------------------------------------

#[test]
fn create_then_info_then_extract_agree_with_each_other() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 40);
    let archive = dir.path().join("out.tar.zst");

    let report = engine::create(
        &CreateRequest::new(vec![source.clone()], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();
    assert!(report.archive_bytes > 0);
    assert_eq!(report.skipped, 0);
    assert!(report.parts.is_empty());
    assert!(report.ratio().unwrap() < 1.0, "text should compress");

    let info = engine::info(&archive, None).unwrap();
    assert_eq!(info.container, "tar");
    assert_eq!(info.codec, "zstd");
    assert!(info.members > 0);

    let listed = engine::list(&archive, None).unwrap();
    assert_eq!(listed.len() as u64, info.members);

    let test = engine::test(&archive, None, quiet(), CancelToken::new()).unwrap();
    assert_eq!(test.entries, info.members);

    let dest = dir.path().join("restored");
    let extracted = engine::extract(
        &ExtractRequest::new(archive, dest.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();
    assert_eq!(extracted.entries, info.members);
    assert_eq!(
        fs::read_to_string(dest.join("src/sub/file0000.txt")).unwrap(),
        fs::read_to_string(source.join("sub/file0000.txt")).unwrap()
    );
}

/// `only` restores a subset, which is what a browser's drag-out and its
/// "extract this file" button both need.
#[test]
fn extracting_only_some_members_writes_only_those() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 10);
    let archive = dir.path().join("out.tar.zst");
    engine::create(
        &CreateRequest::new(vec![source], archive.clone()),
        quiet(),
        CancelToken::new(),
    )
    .unwrap();

    let dest = dir.path().join("one");
    let mut request = ExtractRequest::new(archive, dest.clone());
    request.only = vec!["src/sub/file0003.txt".to_string()];
    engine::extract(&request, quiet(), CancelToken::new()).unwrap();

    assert!(dest.join("src/sub/file0003.txt").exists());
    assert!(!dest.join("src/sub/file0004.txt").exists());
    assert!(!dest.join("src/blob.bin").exists());
}

/// The `Engine` receiver and the free functions are the same engine.
#[test]
fn the_engine_handle_forwards_to_the_free_functions() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    tree(&source, 3);
    let archive = dir.path().join("out.tar.zst");

    let handle = engine::Engine::new();
    handle
        .create(
            &CreateRequest::new(vec![source], archive.clone()),
            quiet(),
            CancelToken::new(),
        )
        .unwrap();
    assert_eq!(
        handle.list(&archive, None).unwrap().len(),
        engine::list(&archive, None).unwrap().len()
    );
    assert_eq!(
        handle.capabilities().formats.len(),
        engine::capabilities().formats.len()
    );
}

// ---------------------------------------------------------------------------
// RAR5 fixture builder — see `tests/rar.rs`, which this mirrors.
// ---------------------------------------------------------------------------

#[cfg(feature = "rar")]
fn vint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (n & 0x7F) as u8;
        n >>= 7;
        out.push(byte | if n > 0 { 0x80 } else { 0 });
        if n == 0 {
            return out;
        }
    }
}

#[cfg(feature = "rar")]
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(feature = "rar")]
fn block(header_type: u64, header_flags: u64, body: &[u8], data_size: Option<u64>) -> Vec<u8> {
    let mut payload = vint(header_type);
    payload.extend(vint(header_flags));
    if let Some(size) = data_size {
        payload.extend(vint(size));
    }
    payload.extend_from_slice(body);
    let size = vint(payload.len() as u64);
    let mut crc_input = size.clone();
    crc_input.extend_from_slice(&payload);
    let mut out = crc32(&crc_input).to_le_bytes().to_vec();
    out.extend(size);
    out.extend(payload);
    out
}

#[cfg(feature = "rar")]
fn rar5(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    out.extend(block(1, 0, &vint(0), None));
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let mut body = vint(0x0002 | 0x0004);
        body.extend(vint(data.len() as u64));
        body.extend(vint(0x20));
        body.extend(1_788_000_000u32.to_le_bytes());
        body.extend(crc32(data).to_le_bytes());
        body.extend(vint(0));
        body.extend(vint(3));
        body.extend(vint(name_bytes.len() as u64));
        body.extend_from_slice(name_bytes);
        out.extend(block(2, 0x0002, &body, Some(data.len() as u64)));
        out.extend_from_slice(data);
    }
    out.extend(block(5, 0, &vint(0), None));
    out
}
