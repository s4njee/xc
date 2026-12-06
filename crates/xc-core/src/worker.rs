//! Jobs in a separate process (backlog API-9).
//!
//! A decoder that crashes, hangs or eats memory on a hostile archive must
//! not take the GUI with it. [`Worker`] runs each job in its own `xc worker`
//! process and returns the same [`JobHandle`] as [`Engine::start`]: the same
//! events, questions, cancellation and [`JobResult`]. A worker that dies
//! ends the job with `WorkerCrashed`; one that goes quiet for longer than
//! the caller allows is killed and ends it with `TimedOut`.
//!
//! The two processes speak newline-delimited JSON ([`ToWorker`],
//! [`FromWorker`]), described in `docs/worker.md`. [`serve`] is the worker's
//! side; the `xc worker` command runs it on standard input and output.
//!
//! # Example
//!
//! ```no_run
//! use std::time::Duration;
//! use xc_core::job::{Request, Test};
//! use xc_core::worker::{Limits, Worker};
//!
//! let worker = Worker::new("xc")
//!     .args(["worker"])
//!     .limits(Limits { memory_bytes: Some(2 << 30), cpu_seconds: Some(600) })
//!     .idle_timeout(Some(Duration::from_secs(30)));
//! let job = worker.start(Request::Test(Test { archive: "untrusted.zip".into() }))?;
//! while let Some(event) = job.events().recv() {
//!     // The same events, and questions, as a job in this process.
//!     let _ = event;
//! }
//! let result = job.wait();
//! println!("{:?}", result.status);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::error::Context;
use crate::job::{Control, Engine, JobControl, JobHandle, JobId, JobResult, NO_STDOUT, Request};
use crate::progress::{self, Event, Observer};
use crate::questions::{self, Answer, QuestionId, QuestionKind};
use crate::{Error, ErrorKind, ErrorReport, Result};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The protocol version. Both sides refuse to talk to another.
pub const PROTOCOL: u32 = 1;

/// The longest line either side accepts, in bytes.
pub const MAX_FRAME: usize = 16 << 20;

/// A message to the worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToWorker {
    /// The first message: the client's protocol version.
    Hello {
        /// The client's protocol version, [`PROTOCOL`].
        protocol: u32,
    },
    /// The second: the one job this worker runs.
    Start {
        /// What to do.
        request: Request,
        /// See [`questions::Options::timeout`].
        #[serde(default)]
        question_timeout_ms: Option<u64>,
    },
    /// Answer a question the job asked.
    Answer {
        /// The question's ID.
        question: QuestionId,
        /// The answer.
        answer: Answer,
    },
    /// Cancel the job.
    Cancel,
}

/// A message from the worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FromWorker {
    /// The reply to `hello`: the worker's protocol and xc version.
    Hello {
        /// The worker's protocol version.
        protocol: u32,
        /// The worker's xc version.
        version: String,
    },
    /// The worker cannot go on, such as for another protocol version or a
    /// malformed message, and exits.
    Refused {
        /// Why.
        error: ErrorReport,
    },
    /// An event of the job.
    Event {
        /// The event.
        event: Event,
    },
    /// An answer the job did not take; the question stays open.
    AnswerRefused {
        /// The question.
        question: QuestionId,
        /// Why the job did not take the answer.
        error: ErrorReport,
    },
    /// The job's result. The last message.
    Result {
        /// The result.
        result: JobResult,
    },
}

/// Read one line of at most [`MAX_FRAME`] bytes. None at the end of input.
fn read_frame<R: BufRead + ?Sized>(input: &mut R) -> Result<Option<String>> {
    let mut line = Vec::new();
    let read = Read::take(&mut *input, MAX_FRAME as u64 + 1)
        .read_until(b'\n', &mut line)
        .context("reading a protocol message")?;
    if read == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(Error::invalid_request(if line.len() > MAX_FRAME {
            "a protocol message is too long"
        } else {
            "a protocol message is truncated"
        }));
    }
    line.pop();
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| Error::invalid_request("a protocol message is not UTF-8"))
}

fn parse<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T> {
    serde_json::from_str(line)
        .map_err(|error| Error::invalid_request(format!("malformed protocol message: {error}")))
}

fn write_frame(output: &mut dyn Write, message: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(message)
        .map_err(|error| Error::new(ErrorKind::Other, format!("encoding a message: {error}")))?;
    line.push(b'\n');
    output.write_all(&line)?;
    output.flush()?;
    Ok(())
}

/// Serve one job on `input` and `output`: the worker's side of the
/// protocol. Returns when the job's result is sent. A protocol error is
/// reported to the client as [`FromWorker::Refused`] and returned.
pub fn serve(
    mut input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<()> {
    let output: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(output)));
    let send = move |message: &FromWorker| -> Result<()> {
        let mut output = output.lock().unwrap_or_else(|p| p.into_inner());
        write_frame(&mut *output, message)
    };
    let refuse = |error: Error| -> Error {
        let _ = send(&FromWorker::Refused {
            error: ErrorReport::from(&error),
        });
        error
    };
    let expect = |input: &mut dyn BufRead, what: &str| -> Result<ToWorker> {
        let line = read_frame(input)?
            .ok_or_else(|| Error::invalid_request(format!("the client closed before {what}")))?;
        parse(&line)
    };
    match expect(&mut input, "hello").map_err(refuse)? {
        ToWorker::Hello { protocol: PROTOCOL } => {}
        ToWorker::Hello { protocol } => {
            return Err(refuse(Error::invalid_request(format!(
                "protocol {protocol} is not supported; this worker speaks {PROTOCOL}"
            ))));
        }
        _ => {
            return Err(refuse(Error::invalid_request(
                "the first message must be hello",
            )));
        }
    }
    send(&FromWorker::Hello {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").into(),
    })?;
    let ToWorker::Start {
        request,
        question_timeout_ms,
    } = expect(&mut input, "start").map_err(refuse)?
    else {
        return Err(refuse(Error::invalid_request(
            "the second message must be start",
        )));
    };
    let options = questions::Options {
        timeout: question_timeout_ms.map(Duration::from_millis),
    };
    let handle = match Engine::new().start_with(request, options) {
        Ok(handle) => handle,
        Err(error) => {
            return send(&FromWorker::Result {
                result: JobResult::failure(&error),
            });
        }
    };

    // Answers and cancellation arrive while the job runs. The client going
    // away cancels the job.
    let control = handle.control();
    let replies = send.clone();
    thread::Builder::new()
        .name("xc-worker-input".into())
        .spawn(move || {
            let mut input = input;
            loop {
                let message = match read_frame(&mut input) {
                    Ok(Some(line)) => parse::<ToWorker>(&line),
                    Ok(None) | Err(_) => {
                        control.cancel();
                        return;
                    }
                };
                match message {
                    Ok(ToWorker::Answer { question, answer }) => {
                        if let Err(error) = control.answer(question, answer) {
                            let _ = replies(&FromWorker::AnswerRefused {
                                question,
                                error: ErrorReport::from(&error),
                            });
                        }
                    }
                    Ok(ToWorker::Cancel) => control.cancel(),
                    // Ignore what does not belong here; a client that
                    // sends nonsense can still cancel.
                    Ok(_) | Err(_) => {}
                }
            }
        })
        .context("starting the worker's input thread")?;

    while let Some(event) = handle.events().recv() {
        if let Err(error) = send(&FromWorker::Event { event }) {
            handle.cancel();
            let _ = handle.wait();
            return Err(error);
        }
    }
    send(&FromWorker::Result {
        result: handle.wait(),
    })
}

/// Resource limits for a worker process, where the operating system
/// supports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// The most address space the worker may use (`RLIMIT_AS`).
    pub memory_bytes: Option<u64>,
    /// The most CPU time the worker may use (`RLIMIT_CPU`); past it the
    /// kernel stops the worker, and the job ends with `WorkerCrashed`.
    pub cpu_seconds: Option<u64>,
}

/// Runs jobs in worker processes: `program` with `args`, normally
/// `xc worker`.
#[derive(Debug)]
pub struct Worker {
    program: PathBuf,
    args: Vec<OsString>,
    limits: Limits,
    idle_timeout: Option<Duration>,
    next_id: AtomicU64,
}

/// How long a cancelled worker has to stop before it is killed.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

impl Worker {
    /// Workers run `program worker`; `program` is the `xc` executable.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: vec!["worker".into()],
            limits: Limits::default(),
            idle_timeout: None,
            next_id: AtomicU64::new(0),
        }
    }

    /// Run `program` with `args` instead of `worker`.
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Apply `limits` to each worker process.
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Kill a worker that sends nothing for this long while no question is
    /// waiting, and end its job with `TimedOut`. Choose it longer than the
    /// quietest phase of a job: an external helper such as `rar` reports
    /// nothing while it works.
    pub fn idle_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.idle_timeout = timeout;
        self
    }

    /// Start `request` in a new worker process, like [`Engine::start`].
    pub fn start(&self, request: Request) -> Result<JobHandle> {
        self.start_with(request, questions::Options::default())
    }

    /// Start `request` in a new worker process. Like [`Engine::start`], an
    /// invalid request fails here and starts nothing.
    pub fn start_with(&self, request: Request, options: questions::Options) -> Result<JobHandle> {
        request.validate()?;
        if request.writes_stdout() {
            return Err(Error::invalid_request(NO_STDOUT));
        }
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // Keep a terminal's interrupt for the caller to decide on.
            .process_group(0);
        let limits = self.limits;
        // SAFETY: the closure runs in the child between fork and exec and
        // only calls setrlimit, which is async-signal-safe.
        unsafe {
            command.pre_exec(move || {
                let set = |resource, soft: u64, hard: u64| {
                    let limit = libc::rlimit {
                        rlim_cur: soft as libc::rlim_t,
                        rlim_max: hard as libc::rlim_t,
                    };
                    if libc::setrlimit(resource, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                };
                if let Some(bytes) = limits.memory_bytes {
                    set(libc::RLIMIT_AS, bytes, bytes)?;
                }
                if let Some(seconds) = limits.cpu_seconds {
                    // SIGXCPU at the soft limit says why; SIGKILL a second
                    // later at the hard one, if that did not stop it.
                    set(libc::RLIMIT_CPU, seconds, seconds.saturating_add(1))?;
                }
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("starting the worker {}", self.program.display()))
            .map_err(|error| {
                error.with_kind(ErrorKind::HelperMissing {
                    helper: "xc worker",
                })
            })?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let remote = Arc::new(Remote {
            stdin: Mutex::new(Some(stdin)),
            waiting: Mutex::new(None),
            closed: AtomicBool::new(false),
            cancelled: Mutex::new(None),
        });
        let id = JobId(self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let (sender, events) = progress::channel();
        let session = Session {
            remote: remote.clone(),
            child: Arc::new(Mutex::new(child)),
            stdout: Some(stdout),
            observer: Arc::new(sender),
            idle_timeout: self.idle_timeout,
        };
        let start = ToWorker::Start {
            request,
            question_timeout_ms: options
                .timeout
                .map(|timeout| timeout.as_millis().try_into().unwrap_or(u64::MAX)),
        };
        let thread = thread::Builder::new()
            .name(format!("xc-worker-{}", id.0))
            .spawn(move || session.run(start))
            .context("starting a worker thread")?;
        Ok(JobHandle::new(
            id,
            events,
            JobControl::new(RemoteControl(remote)),
            thread,
        ))
    }

    /// Start `request` and wait for its result, like [`Engine::run`].
    pub fn run(&self, request: Request) -> JobResult {
        let started = if request.asks_questions() {
            Err(Error::invalid_request(crate::job::NO_ANSWERS))
        } else {
            self.start(request)
        };
        match started {
            Ok(job) => job.wait(),
            Err(error) => JobResult::failure(&error),
        }
    }
}

/// The client's side of one worker: what the job's handle reaches.
struct Remote {
    stdin: Mutex<Option<ChildStdin>>,
    /// The question the worker is waiting on, as the client saw it.
    waiting: Mutex<Option<(QuestionId, QuestionKind)>>,
    /// Nobody can answer questions any more.
    closed: AtomicBool,
    /// When the caller cancelled.
    cancelled: Mutex<Option<Instant>>,
}

impl Remote {
    fn send(&self, message: &ToWorker) -> Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        let Some(stdin) = stdin.as_mut() else {
            return Err(Error::new(ErrorKind::Other, "the worker has ended"));
        };
        write_frame(stdin, message)
    }

    fn cancel(&self) {
        self.cancelled
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert_with(Instant::now);
        // A worker that already ended needs no message.
        let _ = self.send(&ToWorker::Cancel);
    }

    fn question_waiting(&self) -> bool {
        self.waiting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }
}

struct RemoteControl(Arc<Remote>);

impl Control for RemoteControl {
    fn cancel(&self) {
        self.0.cancel();
    }

    fn answer(&self, id: QuestionId, answer: Answer) -> Result<()> {
        let mut waiting = self.0.waiting.lock().unwrap_or_else(|p| p.into_inner());
        match &*waiting {
            Some((waiting_id, kind)) if *waiting_id == id => questions::fits(kind, &answer)?,
            _ => {
                return Err(Error::invalid_request(format!(
                    "question {} is not waiting for an answer",
                    id.0
                )));
            }
        }
        *waiting = None;
        drop(waiting);
        self.0.send(&ToWorker::Answer {
            question: id,
            answer,
        })
    }

    fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
        if self.0.question_waiting() {
            self.0.cancel();
        }
    }
}

/// The thread that talks to one worker.
struct Session {
    remote: Arc<Remote>,
    child: Arc<Mutex<Child>>,
    stdout: Option<std::process::ChildStdout>,
    observer: Arc<dyn Observer>,
    idle_timeout: Option<Duration>,
}

impl Session {
    fn run(mut self, start: ToWorker) -> JobResult {
        let stdout = self.stdout.take().expect("the worker's output");
        let last_heard = Arc::new(Mutex::new(Instant::now()));
        let done = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let watchdog = {
            let (child, remote, last_heard, done, timed_out) = (
                self.child.clone(),
                self.remote.clone(),
                last_heard.clone(),
                done.clone(),
                timed_out.clone(),
            );
            let idle_timeout = self.idle_timeout;
            thread::Builder::new()
                .name("xc-worker-watchdog".into())
                .spawn(move || {
                    while !done.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(50));
                        let quiet = last_heard
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .elapsed();
                        let idle = idle_timeout
                            .is_some_and(|limit| quiet > limit && !remote.question_waiting());
                        let stubborn = remote
                            .cancelled
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .is_some_and(|at| at.elapsed() > CANCEL_GRACE);
                        if idle || stubborn {
                            timed_out.store(idle, Ordering::SeqCst);
                            let _ = child.lock().unwrap_or_else(|p| p.into_inner()).kill();
                            return;
                        }
                    }
                })
                .ok()
        };
        let result = self.converse(stdout, start, &last_heard);
        done.store(true, Ordering::SeqCst);
        // Stop the worker if it is still there, and collect it.
        *self.remote.stdin.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let status = {
            let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
            if result.is_err() {
                let _ = child.kill();
            }
            child.wait()
        };
        if let Some(watchdog) = watchdog {
            let _ = watchdog.join();
        }
        let error = match result {
            Ok(Some(result)) => return result,
            Ok(None) | Err(_) if timed_out.load(Ordering::SeqCst) => Error::new(
                ErrorKind::TimedOut,
                "the worker sent nothing for too long and was stopped",
            ),
            Ok(None) | Err(_)
                if self
                    .remote
                    .cancelled
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .is_some() =>
            {
                Error::new(ErrorKind::Cancelled, "cancelled")
            }
            Ok(None) => match status {
                Ok(status) => Error::new(
                    ErrorKind::WorkerCrashed {
                        exit_code: status.code(),
                        signal: status.signal(),
                    },
                    format!("the worker stopped without a result ({status})"),
                ),
                Err(error) => Error::from(error),
            },
            Err(error) => error,
        };
        JobResult::failure(&error)
    }

    /// Exchange messages until the worker's result. None when the worker
    /// stopped first.
    fn converse(
        &self,
        stdout: std::process::ChildStdout,
        start: ToWorker,
        last_heard: &Mutex<Instant>,
    ) -> Result<Option<JobResult>> {
        let mut input = BufReader::new(stdout);
        // A worker that dies at once only shows as a broken pipe here.
        if self
            .remote
            .send(&ToWorker::Hello { protocol: PROTOCOL })
            .is_err()
        {
            return Ok(None);
        }
        let mut greeted = false;
        loop {
            let Some(line) = read_frame(&mut input)? else {
                return Ok(None);
            };
            *last_heard.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
            match parse::<FromWorker>(&line)? {
                FromWorker::Hello { protocol, version } if !greeted => {
                    if protocol != PROTOCOL {
                        return Err(Error::new(
                            ErrorKind::HelperFailed {
                                helper: "xc worker",
                            },
                            format!(
                                "the worker (xc {version}) speaks protocol {protocol}; \
                                 this client speaks {PROTOCOL}"
                            ),
                        ));
                    }
                    greeted = true;
                    if self.remote.send(&start).is_err() {
                        return Ok(None);
                    }
                }
                FromWorker::Refused { error } => return Err(error.to_error()),
                message if !greeted => {
                    return Err(Error::new(
                        ErrorKind::HelperFailed {
                            helper: "xc worker",
                        },
                        format!("the worker did not say hello: {message:?}"),
                    ));
                }
                FromWorker::Event { event } => {
                    if let Event::Question(question) = &event {
                        *self
                            .remote
                            .waiting
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) =
                            Some((question.id, question.kind.clone()));
                        if self.remote.closed.load(Ordering::SeqCst) {
                            self.remote.cancel();
                        }
                    }
                    self.observer.event(event);
                }
                FromWorker::AnswerRefused { .. } => {}
                FromWorker::Result { result } => return Ok(Some(result)),
                FromWorker::Hello { .. } => {}
            }
        }
    }
}
