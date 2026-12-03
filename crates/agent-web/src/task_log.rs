//! The log of a task page: `agent log --task <id> -n 100000 -f`, run for one open stream and sent to it line by line as
//! server-sent events. The child is started by the dashboard, so it lives exactly as long as the stream: when the
//! client goes, the child is killed, and no log outlives its page.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use agent_core::ids::TaskId;
use agent_runtime::store::Home;
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

/// How many logs may follow at once in one dashboard process; a stream asked for beyond it is refused with 503.
const MAX_FOLLOWS: usize = 4;

/// How many lines of the child's stderr the end of a stream carries: the last ones, which tell why it ended.
const STDERR_TAIL: usize = 20;

/// How often a stream with no new log line writes a comment: a write to a client that has gone fails, which ends the
/// stream and kills its child, so this is the longest a child outlives a closed page.
const KEEP_ALIVE: Duration = Duration::from_secs(1);

/// The comment written as a keep-alive; server-sent events ignore comment lines.
const KEEP_ALIVE_FRAME: &str = ": keep-alive\n\n";

/// How many events a reader thread may queue before it waits for the writer of the stream.
const QUEUED_EVENTS: usize = 64;

/// Size of the pipe between the writer of a stream and its response body, in bytes.
const PIPE_CAPACITY: usize = 16 * 1024;

/// How long the reader thread waits between two checks of the child's exit.
const EXIT_POLL: Duration = Duration::from_millis(20);

/// The program that runs `agent log`, and the slots of the logs followed at once. One per dashboard router.
#[derive(Clone)]
pub(crate) struct TaskLogs {
    /// The `agent` program to start; resolved once when the router is built.
    program: PathBuf,
    /// One permit per followed log; a stream holds its permit until its child is gone.
    slots: Arc<Semaphore>,
}

impl TaskLogs {
    /// The logs of the dashboard that start `program`.
    pub(crate) fn new(program: PathBuf) -> Self {
        Self {
            program,
            slots: Arc::new(Semaphore::new(MAX_FOLLOWS)),
        }
    }
}

/// The `agent` the dashboard starts: the one next to the running `agent-web` binary, and `agent` from the search path
/// when there is none there. Both are resolved once, when the router is built.
pub(crate) fn default_program() -> PathBuf {
    let beside = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map(|exe| exe.with_file_name("agent"));
    match beside {
        Ok(candidate) if candidate.is_file() => candidate,
        Ok(_) => PathBuf::from("agent"),
        // The search path is the documented fallback; the failure to find the binary is not an error of the page.
        Err(error) => {
            tracing::debug!(%error, "the running binary is not found: agent log comes from the search path");
            PathBuf::from("agent")
        }
    }
}

/// The answer of `GET /task/<id>/log` for a task the caller has checked to exist: the lines of `agent log` as a
/// `text/event-stream`, or 503 when the dashboard already follows [`MAX_FOLLOWS`] logs.
pub(crate) fn stream(home: &Home, logs: &TaskLogs, task: &TaskId) -> Response {
    // The only refusal is the limit: the semaphore is never closed.
    let Ok(slot) = Arc::clone(&logs.slots).try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many logs followed, close one").into_response();
    };
    let (writer, reader) = tokio::io::duplex(PIPE_CAPACITY);
    let (events, received) = mpsc::channel(QUEUED_EVENTS);
    let mut command = Command::new(&logs.program);
    command
        .arg("log")
        .arg("--task")
        .arg(task.as_str())
        .args(["-n", "100000", "-f"])
        .env("AGENTS_HOME", home.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match Follow::start(command, events.clone(), slot) {
        Ok(follow) => {
            tokio::spawn(write_events(writer, received, Some(follow)));
        }
        Err(error) => {
            // The path of the program is left out: the page shows what went wrong, not where the binary is.
            let message = format!("cannot start agent log: {:?}", error.kind());
            if let Err(error) = events.try_send(Event::Failed(message)) {
                tracing::debug!(%error, "the end of a log that cannot start is not queued");
            }
            tokio::spawn(write_events(writer, received, None));
        }
    }
    sse_response(reader)
}

/// The response that carries the events of one stream as `text/event-stream`, fed from `reader`.
fn sse_response(reader: DuplexStream) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(ReaderStream::new(reader)),
    )
        .into_response()
}

/// What the reader threads of a log pass to the writer of its stream.
enum Event {
    /// One line of the log's stdout, without its line break.
    Line(String),
    /// The child ended: its exit code (`None` when a signal ended it) and the last lines of its stderr.
    Exited {
        /// The exit code, or `None` when the child was killed by a signal.
        code: Option<i32>,
        /// The last [`STDERR_TAIL`] lines the child wrote to stderr, oldest first.
        stderr: Vec<String>,
    },
    /// The child could not be started or waited for; the message says why, without any path.
    Failed(String),
}

/// A running `agent log` and the owner of its stream. Dropping it kills the child if it still runs, so that a child
/// outlives its stream by at most one [`KEEP_ALIVE`]. The permit is released with it.
struct Follow {
    /// The child, shared with the stdout reader thread, which waits for it and reports how it ended.
    child: Arc<Mutex<Child>>,
    /// The slot of this log among [`MAX_FOLLOWS`]; released when the stream is gone.
    _slot: OwnedSemaphorePermit,
}

impl Follow {
    /// Starts `command` with its stdout and stderr piped, and the reader threads that send its lines to `events`.
    ///
    /// # Errors
    /// The error of starting the child or of starting a reader thread. A child that started and then failed to give
    /// its pipes is not expected: the pipes are requested in `command`, so a missing one is reported as an error.
    fn start(mut command: Command, events: mpsc::Sender<Event>, slot: OwnedSemaphorePermit) -> io::Result<Self> {
        let mut child = command.spawn()?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(io::Error::other("the pipes of agent log are missing"));
        };
        // From here on the child belongs to `follow`: if a thread cannot be started, dropping it kills the child.
        let follow = Self {
            child: Arc::new(Mutex::new(child)),
            _slot: slot,
        };
        let stderr_tail = thread::Builder::new()
            .name("agent-log-stderr".to_owned())
            .spawn(move || stderr_tail(stderr))?;
        let child = Arc::clone(&follow.child);
        thread::Builder::new()
            .name("agent-log-stdout".to_owned())
            .spawn(move || pump_stdout(stdout, &events, &child, stderr_tail))?;
        Ok(follow)
    }
}

impl Drop for Follow {
    /// Kills the child when it still runs. A child that has ended is reaped by its reader thread, which reports it.
    fn drop(&mut self) {
        let mut child = locked(&self.child);
        match child.try_wait() {
            Ok(None) => {
                if let Err(error) = child.kill() {
                    tracing::warn!(%error, "agent log is still running and could not be killed");
                }
            }
            Ok(Some(_)) => {}
            Err(error) => tracing::warn!(%error, "the state of agent log could not be read"),
        }
    }
}

/// The lock of a child. A reader thread that panicked cannot leave the child half-changed, so a poisoned lock is
/// taken as it is.
fn locked(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends the lines of the child's stdout to `events` until the stream ends, then the child's exit. A line is decoded
/// lossily: the log is shown as it is, with replacement characters where the bytes are not text.
fn pump_stdout(
    stdout: ChildStdout,
    events: &mpsc::Sender<Event>,
    child: &Mutex<Child>,
    stderr_tail: JoinHandle<Vec<String>>,
) {
    let mut reader = BufReader::new(stdout);
    let mut buffer = Vec::new();
    loop {
        match next_line(&mut reader, &mut buffer) {
            Ok(Some(line)) => {
                // The receiver is gone: the stream ended. The child is killed here and then waited for below, so it
                // does not stay a zombie; the owner's drop only kills a child that this thread has not reaped yet.
                if events.blocking_send(Event::Line(line)).is_err() {
                    if let Err(error) = locked(child).kill() {
                        tracing::warn!(%error, "agent log could not be stopped after the client went");
                    }
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "reading agent log failed: the log is stopped");
                if let Err(error) = locked(child).kill() {
                    tracing::warn!(%error, "agent log could not be stopped after a read error");
                }
                break;
            }
        }
    }
    let event = match wait_for(child) {
        Ok(status) => Event::Exited {
            code: status.code(),
            stderr: join_tail(stderr_tail),
        },
        Err(error) => Event::Failed(format!("cannot wait for agent log: {:?}", error.kind())),
    };
    if events.blocking_send(event).is_err() {
        tracing::debug!("the end of agent log is not sent: the stream is gone");
    }
}

/// Keeps the last [`STDERR_TAIL`] lines of the child's stderr, and returns them when stderr ends.
fn stderr_tail(stderr: ChildStderr) -> Vec<String> {
    let mut reader = BufReader::new(stderr);
    let mut buffer = Vec::new();
    let mut tail = VecDeque::with_capacity(STDERR_TAIL);
    loop {
        match next_line(&mut reader, &mut buffer) {
            Ok(Some(line)) => {
                if tail.len() == STDERR_TAIL {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "reading the stderr of agent log failed");
                break;
            }
        }
    }
    tail.into()
}

/// The lines of the stderr reader, or none when that thread panicked, which is logged.
fn join_tail(handle: JoinHandle<Vec<String>>) -> Vec<String> {
    let Ok(tail) = handle.join() else {
        tracing::warn!("the stderr reader of agent log panicked");
        return Vec::new();
    };
    tail
}

/// The next line of `reader` without its line break, decoded lossily; `None` at the end of the input.
fn next_line<R: BufRead>(reader: &mut R, buffer: &mut Vec<u8>) -> io::Result<Option<String>> {
    buffer.clear();
    if reader.read_until(b'\n', buffer)? == 0 {
        return Ok(None);
    }
    // A carriage return inside the line would end the line of a server-sent event in the browser and lose the rest.
    Ok(Some(
        String::from_utf8_lossy(trim_line_break(buffer)).replace('\r', " "),
    ))
}

/// `line` without its `\n` or `\r\n` ending.
fn trim_line_break(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Waits until the child has exited, checking it every [`EXIT_POLL`] with the lock held only for each check.
fn wait_for(child: &Mutex<Child>) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = locked(child).try_wait()? {
            return Ok(status);
        }
        thread::sleep(EXIT_POLL);
    }
}

/// Writes the events of one stream to `writer` until the child has ended, or until a write fails (the client is gone).
/// `follow` is held until then: dropping it at the end kills a child that still runs.
async fn write_events(mut writer: DuplexStream, mut events: mpsc::Receiver<Event>, _follow: Option<Follow>) {
    let mut keep_alive = tokio::time::interval_at(Instant::now() + KEEP_ALIVE, KEEP_ALIVE);
    loop {
        let (frame, ended) = tokio::select! {
            event = events.recv() => match event {
                Some(Event::Line(line)) => (format!("data: {line}\n\n"), false),
                Some(Event::Exited { code, stderr }) => (exit_frame(code, &stderr), true),
                Some(Event::Failed(message)) => (format!("event: end\ndata: {message}\n\n"), true),
                // The reader threads are gone without an end: nothing more will come.
                None => return,
            },
            _ = keep_alive.tick() => (KEEP_ALIVE_FRAME.to_owned(), false),
        };
        if let Err(error) = writer.write_all(frame.as_bytes()).await {
            tracing::debug!(%error, "agent log stream ended: the client is gone");
            return;
        }
        if ended {
            return;
        }
    }
}

/// The `end` event of a child that exited: its exit code, then the last lines of its stderr.
fn exit_frame(code: Option<i32>, stderr: &[String]) -> String {
    let mut frame = String::from("event: end\n");
    let status = match code {
        Some(code) => format!("data: exit {code}\n"),
        None => "data: exit signal\n".to_owned(),
    };
    frame.push_str(&status);
    for line in stderr {
        frame.push_str("data: ");
        frame.push_str(line);
        frame.push('\n');
    }
    frame.push('\n');
    frame
}
