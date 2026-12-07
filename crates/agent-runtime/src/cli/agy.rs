//! The Antigravity adapter: `agy -p --output-format stream-json`.
//!
//! `agy` has a five-minute limit on a print-mode turn unless it is given a longer one (`--print-timeout`). It reads its
//! MCP servers from the workspace's `.agents/mcp_config.json`, so the file is laid down in the worktree and kept out of
//! git. Flags the agent's configuration adds, such as `--effort high`, are passed on as they are. A resumed run names
//! the conversation (`--conversation`); the conversation of a new run is the one `agy` reports.
//!
//! The stream is one JSON object a line: `init` (names the conversation), `step_update` (a step of the agent: its
//! response in pieces, or a tool call, each first active and then done) and `result`, which ends the run and holds the
//! final message.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use agent_core::cli::{
    ActivityEvent, BuildRunError, CallEnd, CallOutcome, CallResult, CliAdapter, EmittedCall, OutputCause, OutputError,
    OutputParser, RunMode, RunOutput, RunRequest, RunSpec, RunUsage, StreamOutcome,
};
use agent_core::kinds::CliKind;
use serde::Deserialize;
use serde_json::Value;

use super::calls::{Calls, first_line};
use super::{
    CallUsage, Progress, UsageTally, mcp_file, path_under, read_event, serena_excludes, servers, text_event,
    tool_activity,
};

/// The longest a print-mode turn may take: `agy`'s own limit is five minutes.
const PRINT_TIMEOUT: &str = "8h";

/// Serena's name for Antigravity as its client.
const SERENA_CONTEXT: &str = "antigravity";

/// The MCP configuration file of the workspace, relative to the worktree.
const MCP_FILE: &str = ".agents/mcp_config.json";

/// The `status` of a `result` that ended well.
const SUCCESS_STATUS: &str = "SUCCESS";

/// The tool through which `agy` calls an MCP tool.
const MCP_TOOL: &str = "call_mcp_tool";

/// The most bytes of one response that are put together from its pieces: a bound on a stream that never says a step is
/// done.
const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// The most responses that may be unfinished at once: with [`MAX_RESPONSE_BYTES`] it bounds what the parser holds. A
/// real run has one or two open.
const MAX_OPEN_RESPONSES: usize = 64;

/// The adapter of Antigravity.
#[derive(Debug, Clone, Copy)]
pub struct AgyAdapter;

impl CliAdapter for AgyAdapter {
    fn kind(&self) -> CliKind {
        CliKind::Gemini
    }

    fn build_run(&self, request: &RunRequest) -> Result<RunSpec, BuildRunError> {
        let servers = servers(CliKind::Gemini, request, SERENA_CONTEXT)?;
        let mcp_path = path_under(CliKind::Gemini, &request.working_dir, MCP_FILE)?;

        let mut args: Vec<String> = [
            "--output-format",
            "stream-json",
            "--dangerously-skip-permissions",
            "--print-timeout",
            PRINT_TIMEOUT,
        ]
        .map(str::to_owned)
        .into();
        if let Some(model) = &request.model {
            args.extend(["--model".to_owned(), model.as_str().to_owned()]);
        }
        args.extend(request.extra_args.as_slice().iter().cloned());
        if let RunMode::Resume { session_id } = &request.mode {
            args.extend(["--conversation".to_owned(), session_id.to_string()]);
        }
        args.extend(["-p".to_owned(), request.prompt.clone()]);

        let mut worktree_excludes = vec![MCP_FILE.to_owned()];
        worktree_excludes.extend(serena_excludes(&servers));
        Ok(RunSpec {
            program: request.program.clone(),
            args,
            env: BTreeMap::new(),
            working_dir: request.working_dir.clone(),
            files: vec![mcp_file(CliKind::Gemini, mcp_path, &servers)?],
            worktree_excludes,
        })
    }

    fn parser(&self) -> Box<dyn OutputParser> {
        Box::new(AgyParser {
            progress: Progress::new(),
            pieces: BTreeMap::new(),
            calls: Calls::default(),
            usage: UsageTally::default(),
        })
    }
}

/// A line of the stream, by its `event`.
#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    /// The first event; names the conversation.
    Init {
        /// The conversation of the run.
        conversation_id: Option<String>,
    },
    /// A step of the agent changed.
    StepUpdate {
        /// The step.
        step_update: Step,
    },
    /// The end of the run.
    #[serde(rename = "result")]
    Finished {
        /// How it ended.
        result: Finish,
    },
    /// Any other event.
    #[serde(other)]
    Other,
}

/// A step of the agent.
#[derive(Debug, Deserialize)]
struct Step {
    /// The number of the step in the conversation.
    #[serde(default, rename = "step_index")]
    index: u64,
    /// Whether the step is over.
    state: Option<StepState>,
    /// What kind of step it is.
    #[serde(rename = "step_type")]
    kind: Option<StepType>,
    /// A piece of the agent's response.
    text_delta: Option<String>,
    /// The tool a tool step calls.
    tool_name: Option<String>,
    /// The call and what came of it.
    tool_info: Option<ToolInfo>,
    /// What the step used; the stream shows it on a step that is done.
    usage: Option<StepUsage>,
    /// How long the step took, in seconds, once it is done.
    duration_seconds: Option<f64>,
}

/// The usage of a step as Antigravity reports it. Each part is optional: a part that is absent is not told.
#[derive(Debug, Clone, Copy, Deserialize)]
struct StepUsage {
    /// Tokens of the input that was not read from the cache.
    #[serde(rename = "input_tokens")]
    input: Option<u64>,
    /// Tokens of the input read from the cache.
    #[serde(rename = "cache_read_tokens")]
    cache_read: Option<u64>,
    /// Tokens the model wrote.
    #[serde(rename = "output_tokens")]
    output: Option<u64>,
}

impl StepUsage {
    /// The step as the tally keeps it: its context is its input with what the cache read; none unless both are told.
    fn call(self) -> CallUsage {
        CallUsage {
            context: self.input.and_then(|input| input.checked_add(self.cache_read?)),
            written: self.output,
            cost: None,
        }
    }
}

/// Whether a step is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum StepState {
    /// The step is over.
    Done,
    /// Any other state: the step is still going.
    #[serde(other)]
    Going,
}

/// The kinds of step the adapter tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StepType {
    /// The agent answers in text.
    AgentResponse,
    /// The agent calls a tool.
    Tool,
    /// Any other: the user's input, system messages, ...
    #[serde(other)]
    Other,
}

/// A tool call of a step.
#[derive(Debug, Deserialize)]
struct ToolInfo {
    /// The arguments the tool was called with.
    #[serde(default)]
    parameters: Value,
    /// Why the call failed, if it did.
    error: Option<ToolError>,
}

/// A failed tool call.
#[derive(Debug, Deserialize)]
struct ToolError {
    /// What went wrong.
    message: Option<String>,
    /// The kind of failure.
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// The `result` event.
#[derive(Debug, Deserialize)]
struct Finish {
    /// `SUCCESS`, `ERROR`, ...
    status: Option<String>,
    /// The final message; empty for a run that failed.
    response: Option<String>,
    /// Why the run failed, if it did.
    error: Option<String>,
    /// The conversation of the run.
    conversation_id: Option<String>,
    /// What the whole run used; only its output tokens are read.
    usage: Option<StepUsage>,
}

/// The call of an MCP tool through `call_mcp_tool`, as a step: a call of agentbus, or of another server's tool.
fn mcp_call(parameters: &Value) -> ActivityEvent {
    let text = |key: &str| parameters.get(key).and_then(Value::as_str).unwrap_or_default();
    let name = match text("ServerName") {
        "" => text("ToolName").to_owned(),
        server => format!("{server}.{}", text("ToolName")),
    };
    tool_activity(&name, parameters.get("Arguments").unwrap_or(&Value::Null))
}

/// The first `max` bytes of `text`, fewer when that would cut a character.
fn head(text: &str, max: usize) -> &str {
    match text.split_at_checked(text.floor_char_boundary(max)) {
        Some((head, _)) => head,
        None => text,
    }
}

/// The parser of one `agy` run.
#[derive(Debug)]
struct AgyParser {
    /// What the stream has shown.
    progress: Progress,
    /// The steps of the run with their usage, each counted once under its step number.
    usage: UsageTally,
    /// The pieces of the responses that are not done, by step.
    pieces: BTreeMap<u64, String>,
    /// The calls of the run: each is shown when it is done, so each is paired in the line that shows it.
    calls: Calls,
}

impl AgyParser {
    /// The steps a change of `step` shows; `line` is the line it came from. A response that would be one open
    /// response too many is refused with [`OutputCause::TooManyOpenSteps`] and not kept.
    fn step(&mut self, line: &str, step: Step) -> Result<Vec<ActivityEvent>, OutputError> {
        if let Some(usage) = step.usage {
            self.usage.record(step.index.to_string(), usage.call());
        }
        let done = step.state == Some(StepState::Done);
        Ok(match step.kind {
            Some(StepType::AgentResponse) => {
                if self.pieces.len() >= MAX_OPEN_RESPONSES && !self.pieces.contains_key(&step.index) {
                    return Err(OutputError::new(line, OutputCause::TooManyOpenSteps));
                }
                let text = self.pieces.entry(step.index).or_default();
                if let Some(delta) = &step.text_delta {
                    text.push_str(head(delta, MAX_RESPONSE_BYTES.saturating_sub(text.len())));
                }
                if !done {
                    return Ok(Vec::new());
                }
                let finished = std::mem::take(text);
                self.pieces.remove(&step.index);
                text_event(&finished).into_iter().collect()
            }
            Some(StepType::Tool) if done => self.tool(
                &step.index.to_string(),
                step.tool_name.as_deref(),
                step.tool_info,
                step.duration_seconds,
            ),
            Some(StepType::Tool) => self.started(&step.index.to_string(), step.tool_name.as_deref(), step.tool_info),
            Some(StepType::Other) | None => Vec::new(),
        })
    }

    /// The step of the call of the tool `name` with `info`.
    fn call(name: Option<&str>, info: &ToolInfo) -> ActivityEvent {
        let name = name.unwrap_or_default();
        if name == MCP_TOOL {
            mcp_call(&info.parameters)
        } else {
            tool_activity(name, &info.parameters)
        }
    }

    /// The step an active tool step shows, once: the call, as soon as the stream says it runs.
    fn started(&mut self, id: &str, name: Option<&str>, info: Option<ToolInfo>) -> Vec<ActivityEvent> {
        let Some(info) = info else {
            return Vec::new();
        };
        if self.calls.is_open(id) {
            return Vec::new();
        }
        self.calls.open(Some(id), 0);
        vec![Self::call(name, &info)]
    }

    /// The steps a finished tool step shows: the call, unless it was shown when it started, and, if it failed, the
    /// error; its end is told with it.
    fn tool(
        &mut self,
        id: &str,
        name: Option<&str>,
        info: Option<ToolInfo>,
        seconds: Option<f64>,
    ) -> Vec<ActivityEvent> {
        let Some(info) = info else {
            return Vec::new();
        };
        if self.calls.was_closed(id) {
            // A completion the stream repeats for a call it showed running: its first one told it all. A step index
            // that only ever comes as DONE is not remembered: the stream may number unrelated steps alike.
            return Vec::new();
        }
        let shown = self.calls.is_open(id);
        let mut events = Vec::new();
        if !shown {
            events.push(Self::call(name, &info));
        }
        // A duration that is negative, not a number or too large for a `Duration` is not one the CLI recorded.
        let duration = seconds.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
        let mut result = CallResult {
            outcome: CallOutcome::Ok,
            exit_code: None,
            duration,
            failure: None,
        };
        if let Some(error) = info.error {
            let message = error
                .message
                .or(error.kind)
                .unwrap_or_else(|| "a tool call failed".to_owned());
            result.outcome = CallOutcome::Failed;
            result.failure = first_line(&message);
            events.push(ActivityEvent::Error(message));
        }
        if shown {
            self.calls.close(Some(id), result);
        } else {
            self.calls.end_here(0, result);
        }
        events
    }

    /// The end of the run.
    fn finished(&mut self, line: &str, result: Finish) -> Result<Vec<ActivityEvent>, OutputError> {
        // An empty ID names no session; refusing it here would lose the outcome below.
        if let Some(id) = result.conversation_id.as_deref().filter(|id| !id.is_empty()) {
            self.progress.note_session(line, id)?;
        }
        let mut events = Vec::new();
        if let Some(error) = result.error.as_deref().filter(|error| !error.trim().is_empty()) {
            self.progress.note_error_line(error);
            events.push(ActivityEvent::Error(error.trim().to_owned()));
        }
        let status = result.status.as_deref().unwrap_or("unknown");
        events.push(ActivityEvent::Info(format!("result: {status}")));
        self.progress.stream = if result.status.as_deref() == Some(SUCCESS_STATUS) {
            StreamOutcome::Succeeded
        } else {
            StreamOutcome::Failed
        };
        self.progress.final_message = result.response.filter(|text| !text.trim().is_empty());
        // The result's usage is the total of the run, never a context: only its output tokens are read.
        self.usage.report_written(result.usage.and_then(|usage| usage.output));
        Ok(events)
    }
}

impl AgyParser {
    /// The steps one line shows.
    fn read_line(&mut self, line: &str) -> Result<Vec<ActivityEvent>, OutputError> {
        let Some(event) = read_event::<Event>(line)? else {
            return Ok(Vec::new());
        };
        match event {
            Event::Init { conversation_id } => {
                let Some(id) = conversation_id.filter(|id| !id.is_empty()) else {
                    return Ok(Vec::new());
                };
                self.progress.note_session(line, &id)?;
                Ok(vec![ActivityEvent::Info(format!("session started {id}"))])
            }
            Event::StepUpdate { step_update } => self.step(line, step_update),
            Event::Finished { result } => self.finished(line, result),
            Event::Other => Ok(Vec::new()),
        }
    }
}

impl OutputParser for AgyParser {
    fn session(&self) -> Option<&agent_core::cli::SessionId> {
        self.progress.session_id.as_ref()
    }

    fn push_line(&mut self, line: &str) -> Result<Vec<ActivityEvent>, OutputError> {
        let events = self.read_line(line)?;
        self.calls.line_read(events.len());
        Ok(events)
    }

    fn take_ends(&mut self) -> Vec<CallEnd> {
        self.calls.take()
    }

    fn unfinished(&self) -> Vec<EmittedCall> {
        self.calls.unfinished()
    }

    fn usage(&self) -> RunUsage {
        self.usage.usage()
    }

    fn latest_context(&self) -> Option<u64> {
        self.usage.latest_context()
    }

    fn finish(self: Box<Self>, stderr: &str, tail_lines: NonZeroU32) -> RunOutput {
        self.progress.finish(stderr, tail_lines)
    }
}
