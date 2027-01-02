//! Independent outside-call events and their SQLite rows; payloads never enter daemon logs.
use crate::process::{CaptureError, Captured, ExitReport, PartialOutput, Stream};
use agent_core::kinds::UnknownKeyword;
use agent_core::state::Timestamp;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::{fmt, time::Duration};
use tracing::{Level, Metadata};

mod read;
pub(super) use read::read_rows_within;
pub use read::{CallQuery, CallRow, CallWindow};
pub(super) use read::{read_rows, read_rows_of_tasks, read_rows_of_tasks_within};

/// Private routing target, excluded from standard-error logging.
pub(super) const TARGET: &str = "agent_runtime::calls";
/// Callsite for events that bypass cached subscriber interest.
static CALLSITE: tracing::callsite::DefaultCallsite = tracing::callsite::DefaultCallsite::new(&METADATA);
/// One serialized, typed payload keeps the event's schema independent of daemon-log fields.
static METADATA: Metadata<'static> = Metadata::new(
    "outside_call_recorded",
    TARGET,
    Level::INFO,
    Some(file!()),
    Some(line!()),
    Some(module_path!()),
    tracing::field::FieldSet::new(&["call", "stdout", "stderr"], tracing::callsite::Identifier(&CALLSITE)),
    tracing::metadata::Kind::EVENT,
);
/// The tool whose process was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    /// A git command.
    Git,
    /// A bus subcommand, never the run's MCP server.
    Agentbus,
    /// A GitHub request.
    Github,
}
impl Tool {
    /// Stable database spelling.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Agentbus => "agentbus",
            Self::Github => "github",
        }
    }
}

impl fmt::Display for Tool {
    /// The database spelling: `git`, `agentbus` or `github`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Tool {
    type Err = UnknownKeyword;

    /// Parses the stored spelling of a tool; any other text is an [`UnknownKeyword`].
    fn from_str(text: &str) -> Result<Self, UnknownKeyword> {
        match text {
            "git" => Ok(Self::Git),
            "agentbus" => Ok(Self::Agentbus),
            "github" => Ok(Self::Github),
            other => Err(UnknownKeyword {
                what: "outside call tool",
                value: other.to_owned(),
                expected: &["git", "agentbus", "github"],
            }),
        }
    }
}
/// Whether an answer arrived and indicated success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Exit zero or a successful HTTP response.
    Ok,
    /// A completed process or request failed.
    Failed,
    /// No answer arrived.
    Error,
}
impl Outcome {
    /// Stable database spelling.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for Outcome {
    /// The database spelling: `ok`, `failed` or `error`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Outcome {
    type Err = UnknownKeyword;

    /// Parses the stored spelling of an outcome; any other text is an [`UnknownKeyword`].
    fn from_str(text: &str) -> Result<Self, UnknownKeyword> {
        match text {
            "ok" => Ok(Self::Ok),
            "failed" => Ok(Self::Failed),
            "error" => Ok(Self::Error),
            other => Err(UnknownKeyword {
                what: "outside call outcome",
                value: other.to_owned(),
                expected: &["ok", "failed", "error"],
            }),
        }
    }
}
/// Wire payload. Output bytes are not part of its JSON: they travel as the `stdout` and `stderr` byte fields of the
/// event, so no integer array of them is ever encoded. The layer fills the two vectors after decoding.
#[derive(Serialize, Deserialize)]
pub(super) struct Call {
    /// Tool category.
    tool: Tool,
    /// Existing operation label.
    operation: String,
    /// Exact arguments after the program name, with lossy OS-string conversion.
    args: Vec<String>,
    /// Explicit working directory; absent when inherited.
    dir: Option<String>,
    /// Elapsed milliseconds, saturating at SQLite's signed bound.
    duration_ms: u64,
    /// Exit code or status, absent for signals and failed starts.
    code: Option<i32>,
    /// Completion category.
    outcome: Outcome,
    /// Captured stdout prefix, sanitized before enqueueing; empty on the wire.
    #[serde(skip)]
    pub(super) stdout: Vec<u8>,
    /// Full original stdout length, including bytes dropped by capture.
    stdout_bytes: u64,
    /// Captured stderr prefix, sanitized before enqueueing; empty on the wire.
    #[serde(skip)]
    pub(super) stderr: Vec<u8>,
    /// Full original stderr length, including bytes dropped by capture.
    stderr_bytes: u64,
}
/// A sanitized call ready for the single history writer.
pub struct CallRecord {
    /// Completion time from the system clock, never the daemon's injected one.
    pub(super) at: Timestamp,
    /// Sanitized and bounded call payload.
    pub(super) call: Call,
    /// Enclosing team, redacted before storage.
    pub(super) team: Option<String>,
    /// Enclosing task, redacted before storage.
    pub(super) task: Option<String>,
    /// Enclosing run, present only with a task.
    pub(super) run: Option<String>,
}
impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call").finish_non_exhaustive()
    }
}
impl fmt::Debug for Attempt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attempt").finish_non_exhaustive()
    }
}
impl fmt::Debug for CallRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallRecord")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}
/// A call insert failed without changing the wrapped process's result.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CallWriteError {
    /// SQLite refused the row or retention query.
    #[error("cannot write outside call")]
    Database(#[from] rusqlite::Error),
    /// The argument list could not be encoded.
    #[error("cannot encode outside call arguments")]
    Json(#[from] serde_json::Error),
    /// An original byte count exceeds SQLite's integer range.
    #[error("outside call byte count is out of range")]
    Number(#[from] std::num::TryFromIntError),
}
/// Arguments and working directory captured before process ownership passes to capture.
pub(crate) struct Attempt {
    /// Tool category.
    tool: Tool,
    /// Existing operation label.
    operation: String,
    /// Arguments as passed to the process, with lossy OS-string conversion.
    args: Vec<String>,
    /// Explicit working directory, if any.
    dir: Option<String>,
}
impl Attempt {
    /// Snapshots command metadata without environment variables or standard input.
    pub(crate) fn new(tool: Tool, operation: String, process: &tokio::process::Command) -> Self {
        let command = process.as_std();
        Self {
            tool,
            operation,
            args: command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            dir: command.get_current_dir().map(|dir| dir.to_string_lossy().into_owned()),
        }
    }
}
/// Records one attempt without changing its diagnostics or result. A run that ended in an error reports the output
/// it read before that, from `partial`; a finished run reports its own streams.
pub(crate) fn record(
    attempt: Attempt,
    duration: Duration,
    result: &Result<Captured, CaptureError>,
    partial: &PartialOutput,
) {
    let (code, outcome, streams) = match result {
        Ok(captured) => (
            match captured.exit {
                ExitReport::Exited { code } => Some(code),
                ExitReport::Signaled { .. } => None,
            },
            if captured.exit.succeeded() {
                Outcome::Ok
            } else {
                Outcome::Failed
            },
            (&captured.stdout, &captured.stderr),
        ),
        // The caller handles the process error; the journal only classifies the attempt and keeps what was read.
        Err(_) => (None, Outcome::Error, (&partial.stdout, &partial.stderr)),
    };
    let (stdout, stderr) = streams;
    let total = |stream: &Stream| {
        u64::try_from(stream.bytes.len())
            .unwrap_or(u64::MAX)
            .saturating_add(stream.dropped)
    };
    let call = Call {
        tool: attempt.tool,
        operation: attempt.operation,
        args: attempt.args,
        dir: attempt.dir,
        duration_ms: duration_ms(duration),
        code,
        outcome,
        stdout: Vec::new(),
        stdout_bytes: total(stdout),
        stderr: Vec::new(),
        stderr_bytes: total(stderr),
    };
    // The streams travel whole: the layer redacts them before it cuts them to the kept prefix, so a secret that
    // straddles the kept length cannot leave a partial value behind.
    emit(&call, &stdout.bytes, &stderr.bytes);
}

/// Milliseconds of `duration` for a row, saturating at SQLite's signed bound.
fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis())
        .unwrap_or(u64::MAX)
        .min(i64::MAX.unsigned_abs())
}

/// Emits the event of one finished call: its metadata as JSON, and its two outputs as byte fields of the same event.
/// `call` carries no output bytes; its `*_bytes` are the full lengths the caller measured.
fn emit(call: &Call, stdout: &[u8], stderr: &[u8]) {
    match serde_json::to_string(call) {
        Ok(json) => dispatch(&json, stdout, stderr),
        Err(error) => tracing::warn!(%error, "cannot encode outside call"),
    }
}

/// One finished HTTP attempt of the GitHub client. Its streams are the response body and the request body; they are
/// borrowed, so the client keeps its own copies and nothing is cloned for the record.
pub(crate) struct HttpAttempt<'a> {
    /// Existing operation label, with ` #<attempt>` from the second attempt on.
    pub(crate) operation: String,
    /// The HTTP method and the path with its query; never the base URL or the headers.
    pub(crate) args: Vec<String>,
    /// Time from sending the request to the end of its answer.
    pub(crate) duration: Duration,
    /// The HTTP status, absent when no status was read.
    pub(crate) code: Option<i32>,
    /// Success, a status that is not a success, or no answer.
    pub(crate) outcome: Outcome,
    /// The response body as read, at most the client's limit.
    pub(crate) stdout: &'a [u8],
    /// The request body as sent; empty when the request has none.
    pub(crate) stderr: &'a [u8],
}

/// Records one HTTP attempt, redacted and cut by the layer like a process call.
pub(crate) fn record_http(attempt: HttpAttempt<'_>) {
    let call = Call {
        tool: Tool::Github,
        operation: attempt.operation,
        args: attempt.args,
        dir: None,
        duration_ms: duration_ms(attempt.duration),
        code: attempt.code,
        outcome: attempt.outcome,
        stdout: Vec::new(),
        stdout_bytes: u64::try_from(attempt.stdout.len()).unwrap_or(u64::MAX),
        stderr: Vec::new(),
        stderr_bytes: u64::try_from(attempt.stderr.len()).unwrap_or(u64::MAX),
    };
    emit(&call, attempt.stdout, attempt.stderr);
}

/// Emits the call event once, with its JSON and both outputs as byte fields in the same event.
fn dispatch(json: &str, stdout: &[u8], stderr: &[u8]) {
    tracing::Event::dispatch(
        &METADATA,
        &tracing::valueset!(METADATA.fields(), call = json, stdout = stdout, stderr = stderr),
    );
}
impl Call {
    /// Redacts before cutting so a credential crossing the cut cannot leave a partial value.
    /// Returns false when a replacement still contains a configured credential.
    pub(super) fn sanitize(&mut self, redactor: &super::redact::Redactor, limit: u32) -> bool {
        let text = |value: &str| redactor.text(&hide_user_info(value));
        self.operation = text(&self.operation);
        self.args.iter_mut().for_each(|arg| *arg = text(arg));
        self.dir = self.dir.as_deref().map(text);
        for bytes in [&mut self.stdout, &mut self.stderr] {
            let decoded = String::from_utf8_lossy(bytes);
            let redacted = text(&decoded);
            // Preserve original byte boundaries when redaction has not rewritten the stream.
            let source = if redacted == decoded {
                bytes.as_slice()
            } else {
                redacted.as_bytes()
            };
            let prefix: Vec<u8> = source
                .iter()
                .copied()
                .take(usize::try_from(limit).unwrap_or(usize::MAX))
                .collect();
            *bytes = String::from_utf8_lossy(&prefix).into_owned().into_bytes();
        }
        let safe = |value: &str| !redactor.contains(value);
        safe(self.tool.as_str())
            && safe(self.outcome.as_str())
            && safe(&self.operation)
            && self.args.iter().all(|arg| safe(arg))
            && self.dir.as_deref().is_none_or(safe)
            && safe(&String::from_utf8_lossy(&self.stdout))
            && safe(&String::from_utf8_lossy(&self.stderr))
    }
}
/// Hides the last `@`-delimited user-info in each URL authority, before path, query or fragment.
pub(super) fn hide_user_info(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("://") {
        result.push_str(before);
        result.push_str("://");
        let end = after
            .find(|c: char| matches!(c, '/' | '?' | '#' | '"') || c.is_whitespace())
            .unwrap_or(after.len());
        let (authority, tail) = after.split_at(end);
        if let Some((_, host)) = authority.rsplit_once('@') {
            result.push_str("***@");
            result.push_str(host);
        } else {
            result.push_str(authority);
        }
        rest = tail;
    }
    result.push_str(rest);
    result
}
/// Writes one already sanitized record through the sole writer connection.
pub(super) fn insert(connection: &rusqlite::Connection, record: &CallRecord) -> Result<(), CallWriteError> {
    let call = &record.call;
    connection.execute(
        "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,stdout_bytes,stderr,stderr_bytes) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        rusqlite::params![record.at.to_string(), call.tool.as_str(), call.operation, serde_json::to_string(&call.args)?, call.dir,
            record.team, record.task, record.run, i64::try_from(call.duration_ms)?, call.code, call.outcome.as_str(),
            String::from_utf8_lossy(&call.stdout), i64::try_from(call.stdout_bytes)?, String::from_utf8_lossy(&call.stderr), i64::try_from(call.stderr_bytes)?],
    )?;
    Ok(())
}
/// Deletes calls strictly before a normalized timestamp cutoff, independently of round ownership.
pub(super) fn retain(connection: &rusqlite::Connection, before: Timestamp) -> Result<(), super::RetainError> {
    connection.execute(
        concat!(
            "DELETE FROM outside_calls WHERE (",
            super::codec::time_key_sql!("at"),
            ") < ?1"
        ),
        [super::codec::time_key(before)],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
