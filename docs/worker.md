# Worker protocol, version 1

`xc worker` runs one job for a GUI in a separate process, so that a decoder
that crashes, hangs or eats memory on a hostile archive cannot take the GUI
with it (ADR 0001). `xc_core::worker::Worker` is the client: it starts the
process, speaks this protocol, and returns the same `JobHandle` as
`Engine::start`, with the same events, questions, cancellation and result.
Most callers never see the messages below; they matter to a client in
another language.

## Framing

Messages are UTF-8 JSON objects, one per line, each ending with LF. A line
may be at most 16 MiB. Each message has a `type`. The client writes to the
worker's standard input and reads its standard output; the worker writes
nothing else there, and nothing to a terminal.

## Conversation

1. The client sends `{"type": "hello", "protocol": 1}`.
2. The worker replies `{"type": "hello", "protocol": 1, "version": "0.1.0"}`
   with its xc version, or, for any other protocol number,
   `{"type": "refused", "error": {...}}`, and exits with status 1. A client
   that receives another protocol number stops the worker; the job fails
   with `HelperFailed { helper: "xc worker" }`.
3. The client sends `{"type": "start", "request": {...}}`: one
   [job request](jobs.md#requests), and optionally `"question_timeout_ms"`
   ([questions](jobs.md#questions)).
4. The worker sends `{"type": "event", "event": {...}}` for each
   [event](events.md), including questions.
5. While the job runs, the client may send
   `{"type": "answer", "question": 1, "answer": {...}}` and
   `{"type": "cancel"}`. An answer the job does not take comes back as
   `{"type": "answer_refused", "question": 1, "error": {...}}`; the Rust
   client checks answers itself first, as an in-process job does.
6. The worker sends `{"type": "result", "result": {...}}`, the
   [job's result](jobs.md#results), and exits with status 0.

A request that fails validation still ends with a `result`, of status
`failed`. Closing the worker's standard input cancels the job: a GUI that
dies does not leave work running. A malformed message before `start` is
`refused`; after it, the worker ignores it.

```json
{"type":"hello","protocol":1}
{"type":"start","request":{"op":"extract","archive":"photos.zip","destination":"photos","conflicts":"ask"}}
```

```json
{"type":"hello","protocol":1,"version":"0.1.0"}
{"type":"event","event":{"event":"phase","data":"extracting"}}
{"type":"event","event":{"event":"entry_started","data":{"id":1,"path":"a.jpg","size":5}}}
{"type":"event","event":{"event":"question","data":{"id":1,"question":"conflict","path":"a.jpg",…}}}
{"type":"result","result":{"status":"succeeded",…}}
```

## Failures the client reports

| What happened | Status and error kind |
|---|---|
| The worker exited or was killed without a result, including by a resource limit | `failed`, `WorkerCrashed { exit_code, signal }` |
| The worker sent nothing for longer than `Worker::idle_timeout`, while no question waited | `failed`, `TimedOut`; the worker is killed |
| The worker did not stop within 2 seconds of `cancel` | `cancelled`; the worker is killed |
| The worker program is missing | `Worker::start` fails with `HelperMissing` |
| Another protocol version | `failed`, `HelperFailed { helper: "xc worker" }` |

`Worker::limits` sets the worker's address space (`RLIMIT_AS`) and CPU time
(`RLIMIT_CPU`; past it the kernel sends `SIGXCPU`, then `SIGKILL` a second
later). The worker runs in its own process group, so a terminal's interrupt
does not reach it; the client decides when to cancel. The worker's standard
error is discarded.

`crates/xc-cli/tests/worker.rs` runs every operation in process and through
the worker and compares the results, and checks questions, cancellation, a
CPU limit, a memory limit, a hang and both version checks.
