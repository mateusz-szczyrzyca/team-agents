//! The Claude Code adapter: `claude -p --output-format stream-json`.
//!
//! A run is `claude -p` with an MCP file and a settings file in the run's directory. The MCP file names the servers of
//! the run; the settings turn Claude Code's own attribution off (the commit trailers are the harness's), switch its
//! tool search off so that the agentbus tools are all there from the first turn, forbid background tasks (a headless
//! run ends with its turn and would kill them) and give its Bash tool a timeout long enough for a gate. The session of
//! a new run is the ID the harness made up (`--session-id`); a resumed run names it (`--resume`). Every run is strict
//! about MCP servers, has no skills and is not given the built-in tools it has no use for.
//!
//! The stream is one JSON object a line: `system` (`init` names the session and the model), `assistant` and `user`
//! (their content blocks: text, tool calls and their results) and `result`, which ends the run and holds the final
//! message.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use agent_core::cli::{
    ActivityEvent, BuildRunError, CallEnd, CliAdapter, EmittedCall, OutputError, OutputParser, RunMode, RunOutput,
    RunRequest, RunSpec, RunUsage, StreamOutcome, UnseenEnd,
};
use agent_core::config::Limits;
use agent_core::kinds::CliKind;
use agent_core::limit_reading::{LimitReading, LimitWindow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::calls::{Calls, Closed, result_of};
use super::{
    CallUsage, Progress, UsageTally, json_file, mcp_file, path_text, path_under, read_event, refused, serena_excludes,
    servers, text_event, tool_activity,
};

/// The longest a command of the agent's Bash tool may run, by default and at most: a gate runs in the foreground.
const BASH_TIMEOUT: Duration = Duration::from_mins(20);

/// Serena's name for Claude Code as its client.
const SERENA_CONTEXT: &str = "claude-code";

/// The name of the MCP configuration file in the run's directory.
const MCP_FILE: &str = "mcp.json";

/// The name of the settings file in the run's directory.
const SETTINGS_FILE: &str = "claude-settings.json";

/// Built-in tools of Claude Code that a headless run of the harness must not use or that only cost context, in the
/// order they are passed to `--disallowedTools`.
const DISALLOWED_TOOLS: [&str; 18] = [
    "CronCreate",
    "CronDelete",
    "CronList",
    "DesignSync",
    "EnterWorktree",
    "ExitWorktree",
    "ListAgents",
    "ListMcpResourcesTool",
    "Monitor",
    "NotebookEdit",
    "PushNotification",
    "ReadMcpResourceDirTool",
    "ReadMcpResourceTool",
    "RemoteTrigger",
    "ReportFindings",
    "ScheduleWakeup",
    "SendMessage",
    "Workflow",
];

/// The subtype of a `result` that ended well.
const SUCCESS_SUBTYPE: &str = "success";

/// The subtype of a `result` that used up the run's `--max-turns`.
const MAX_TURNS_SUBTYPE: &str = "error_max_turns";

/// The start of the key of a model call whose message the stream gives no ID: such a call is counted once, under its
/// own number.
const ANONYMOUS_CALL: &str = "anonymous-call-";

/// The adapter of Claude Code.
#[derive(Debug, Clone, Copy)]
pub struct ClaudeAdapter;

/// Claude Code's `attribution` setting: the text it adds to a commit and to a pull request.
#[derive(Debug, Serialize)]
struct Attribution {
    /// The trailer of a commit; empty for none.
    commit: &'static str,
    /// The line of a pull request; empty for none.
    pr: &'static str,
}

/// The settings of a run, as `--settings` takes them.
#[derive(Debug, Serialize)]
struct Settings {
    /// Whether Claude Code adds a `Co-Authored-By` trailer; never.
    #[serde(rename = "includeCoAuthoredBy")]
    include_co_authored_by: bool,
    /// Its attribution of commits and pull requests; none.
    attribution: Attribution,
    /// Environment variables of the run's tools, which win over the human's own settings.
    env: BTreeMap<&'static str, String>,
}

/// The settings of every run.
fn settings() -> Settings {
    let bash_timeout_ms = BASH_TIMEOUT.as_millis().to_string();
    Settings {
        include_co_authored_by: false,
        attribution: Attribution { commit: "", pr: "" },
        env: BTreeMap::from([
            ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1".to_owned()),
            ("BASH_DEFAULT_TIMEOUT_MS", bash_timeout_ms.clone()),
            ("BASH_MAX_TIMEOUT_MS", bash_timeout_ms),
            ("ENABLE_TOOL_SEARCH", "false".to_owned()),
            // The first keeps the human's own memory (`~/.claude/projects/<repo>/memory/`) out of every run; the
            // second keeps the human's claude.ai connectors out even if a run is not strict.
            ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1".to_owned()),
            ("ENABLE_CLAUDEAI_MCP_SERVERS", "false".to_owned()),
        ]),
    }
}

impl CliAdapter for ClaudeAdapter {
    fn kind(&self) -> CliKind {
        CliKind::Claude
    }

    fn build_run(&self, request: &RunRequest) -> Result<RunSpec, BuildRunError> {
        self.build_run_with_max_turns(request, Limits::default().max_turns)
    }

    fn build_run_with_max_turns(&self, request: &RunRequest, max_turns: NonZeroU32) -> Result<RunSpec, BuildRunError> {
        let max_turns = max_turns.to_string();
        let servers = servers(CliKind::Claude, request, SERENA_CONTEXT)?;
        let mcp_path = path_under(CliKind::Claude, &request.run_dir, MCP_FILE)?;
        let settings_path = path_under(CliKind::Claude, &request.run_dir, SETTINGS_FILE)?;

        let mut args: Vec<String> = [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--dangerously-skip-permissions",
            "--mcp-config",
            path_text(CliKind::Claude, mcp_path.as_path())?,
            "--max-turns",
            &max_turns,
        ]
        .map(str::to_owned)
        .into();
        // A run is given only the servers of its request, none of the human's own or of their claude.ai connectors,
        // no skill and none of the tools it has no use for: they only cost context.
        args.extend([
            "--strict-mcp-config".to_owned(),
            "--disallowedTools".to_owned(),
            DISALLOWED_TOOLS.join(","),
            "--disable-slash-commands".to_owned(),
            "--settings".to_owned(),
            path_text(CliKind::Claude, settings_path.as_path())?.to_owned(),
        ]);
        if let Some(model) = &request.model {
            args.extend(["--model".to_owned(), model.as_str().to_owned()]);
        }
        match &request.mode {
            RunMode::New { session_id } => args.extend(["--session-id".to_owned(), session_id.to_string()]),
            RunMode::Resume { session_id } => args.extend(["--resume".to_owned(), session_id.to_string()]),
        }
        args.extend(request.extra_args.as_slice().iter().cloned());
        args.push(request.prompt.clone());

        Ok(RunSpec {
            program: request.program.clone(),
            args,
            env: BTreeMap::new(),
            working_dir: request.working_dir.clone(),
            files: vec![
                mcp_file(CliKind::Claude, mcp_path, &servers)?,
                json_file(CliKind::Claude, settings_path, &settings())?,
            ],
            worktree_excludes: serena_excludes(&servers),
        })
    }

    fn parser(&self) -> Box<dyn OutputParser> {
        Box::new(ClaudeParser {
            progress: Progress::new(),
            usage: UsageTally::default(),
            total_cost_usd: None,
            windows: BTreeMap::new(),
            calls: Calls::default(),
        })
    }
}

/// A line of the stream, by its `type`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    /// Metadata of the run; `init` opens it.
    System(System),
    /// A message of the model.
    Assistant(Turn),
    /// What the tools answered.
    User(Turn),
    /// The end of the run.
    Result(Finish),
    /// A rate-limit window of the account: a refusal when it rejected the request.
    RateLimitEvent(RateLimitEvent),
    /// Any other event: partial messages, ...
    #[serde(other)]
    Other,
}

/// The `rate_limit_event` event: the state of one rate-limit window.
#[derive(Debug, Deserialize)]
struct RateLimitEvent {
    /// The window; absent in an event that names none.
    rate_limit_info: Option<RateLimitInfo>,
}

/// The state of a rate-limit window.
#[derive(Debug, Deserialize)]
struct RateLimitInfo {
    /// `allowed`, or `rejected` when the window refused the request.
    status: Option<String>,
    /// The windows of the account with their use; any JSON, because Claude Code's shape of it is observed and not a
    /// contract: what [`readings_of`] cannot read is no reading.
    #[serde(rename = "unifiedWindows")]
    unified_windows: Option<Value>,
}

/// The windows a `rate_limit_event` of Claude Code 2.1 can tell of, by their key in `unifiedWindows`.
const READ_WINDOWS: [(&str, LimitWindow); 2] = [
    ("five_hour", LimitWindow::FiveHour),
    ("seven_day", LimitWindow::SevenDay),
];

/// One window in `unifiedWindows`.
#[derive(Debug, Deserialize)]
struct UnifiedWindow {
    /// The used share of the window, 0 to 1.
    utilization: f64,
    /// When the window resets, in seconds since the Unix epoch.
    #[serde(rename = "resetsAt")]
    resets_at: i64,
}

/// The readings `unified` tells of the windows the harness knows. A window that is missing, is not the shape Claude Code
/// 2.1 writes or tells a value no reading can hold is skipped: that is no error, so that a change of Claude Code's
/// records costs a reading and never the run.
fn readings_of(unified: &Value) -> Vec<LimitReading> {
    READ_WINDOWS
        .iter()
        .filter_map(|&(key, window)| {
            // Only an object is the shape of a window: serde would also read a struct from a two-element array.
            let value = unified.get(key).filter(|value| value.is_object())?;
            let Ok(raw) = UnifiedWindow::deserialize(value) else {
                return None;
            };
            let Ok(reading) = LimitReading::from_unix(window, raw.utilization, raw.resets_at) else {
                return None;
            };
            Some(reading)
        })
        .collect()
}

impl RateLimitEvent {
    /// Whether the window refused the request: such an event is kept for the error tail, where its reset time is read.
    fn rejected(&self) -> bool {
        self.rate_limit_info
            .as_ref()
            .and_then(|info| info.status.as_deref())
            .is_some_and(|status| status == "rejected")
    }
}

/// What a `system` event says.
#[derive(Debug, Deserialize)]
struct System {
    /// Which kind of system event it is.
    subtype: Option<SystemSubtype>,
    /// The session of the run.
    session_id: Option<String>,
    /// The model that runs.
    model: Option<String>,
}

/// The kinds of `system` event the adapter tells apart.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SystemSubtype {
    /// The first event of the run.
    Init,
    /// Anything else: hooks, token estimates, ...
    #[serde(other)]
    Other,
}

/// An `assistant` or `user` event.
#[derive(Debug, Deserialize)]
struct Turn {
    /// The message.
    message: Message,
}

/// The message of a turn.
#[derive(Debug, Deserialize)]
struct Message {
    /// Its content: blocks, or for the prompt of the user turn a bare text.
    #[serde(default)]
    content: Value,
    /// The API message's ID: the content blocks of one model call share it.
    id: Option<String>,
    /// What the model call used; absent on the prompt of the user turn.
    usage: Option<ClaudeUsage>,
}

/// The usage of one model call as the API reports it. Each part is optional: a part that is absent is not told.
#[derive(Debug, Clone, Copy, Deserialize)]
struct ClaudeUsage {
    /// Tokens of the input that was not read from or written to the cache.
    #[serde(rename = "input_tokens")]
    input: Option<u64>,
    /// Tokens of the input read from the cache.
    #[serde(rename = "cache_read_input_tokens")]
    cache_read: Option<u64>,
    /// Tokens of the input written to the cache.
    #[serde(rename = "cache_creation_input_tokens")]
    cache_creation: Option<u64>,
    /// Tokens the model wrote.
    #[serde(rename = "output_tokens")]
    output: Option<u64>,
}

impl ClaudeUsage {
    /// The context of the call: its input with what came from the cache and what went into it. None unless all three
    /// parts are told, since a missing one would make the size a guess.
    fn context(self) -> Option<u64> {
        self.input?
            .checked_add(self.cache_read?)?
            .checked_add(self.cache_creation?)
    }

    /// The call as the tally keeps it: no cost, which the result of the run reports as a total.
    fn call(self) -> CallUsage {
        CallUsage {
            context: self.context(),
            written: self.output,
            cost: None,
        }
    }
}

/// A block of a message.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block {
    /// Something the model said.
    Text {
        /// What it said.
        text: String,
    },
    /// A call of a tool.
    ToolUse {
        /// The ID with which the call's result names it.
        #[serde(default)]
        id: Option<String>,
        /// The tool.
        name: String,
        /// Its input.
        #[serde(default)]
        input: Value,
    },
    /// The answer of a tool.
    ToolResult {
        /// The ID of the call the result is for.
        #[serde(default)]
        tool_use_id: Option<String>,
        /// Whether the call failed; absent or null for a call that did not.
        #[serde(default)]
        is_error: Option<bool>,
        /// What the tool answered: a text or blocks.
        #[serde(default)]
        content: Value,
    },
    /// Anything else: thinking, images, ...
    #[serde(other)]
    Other,
}

/// The `result` event: how the run ended.
#[derive(Debug, Deserialize)]
struct Finish {
    /// `success`, or `error_max_turns`, `error_during_execution`, ...
    subtype: Option<String>,
    /// Whether the result reports an error, whatever its subtype; absent or null for one that does not.
    #[serde(default)]
    is_error: Option<bool>,
    /// The final message; an error result may have none.
    result: Option<String>,
    /// The messages of an error result (`error_during_execution`, ...), which may come with no `result`.
    #[serde(default)]
    errors: Vec<String>,
    /// The session of the run.
    session_id: Option<String>,
    /// How many turns the run took.
    num_turns: Option<u64>,
    /// The cost of the whole run in US dollars, as the CLI reports it.
    total_cost_usd: Option<f64>,
    /// What the whole run used; only its output tokens are read.
    usage: Option<ClaudeUsage>,
}

impl Finish {
    /// Whether the run ended in failure.
    fn failed(&self) -> bool {
        self.is_error == Some(true)
            || self
                .subtype
                .as_deref()
                .is_some_and(|subtype| subtype != SUCCESS_SUBTYPE)
    }

    /// The line the activity log shows for the end of the run.
    fn summary(&self) -> String {
        let subtype = self.subtype.as_deref().unwrap_or("unknown");
        match self.num_turns {
            Some(turns) => format!("result: {subtype}, turns: {turns}"),
            None => format!("result: {subtype}"),
        }
    }
}

/// The blocks of a turn's `content`; a bare text, such as the prompt, has none.
fn parse_blocks(line: &str, content: Value) -> Result<Vec<Block>, OutputError> {
    match content {
        Value::Array(_) => serde_json::from_value(content).map_err(|source| refused(line, source)),
        _ => Ok(Vec::new()),
    }
}

/// The text of what a tool answered: a text as it is, blocks by their texts, anything else as JSON.
fn answer_text(content: &Value) -> String {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    };
    let text = text.trim();
    if text.is_empty() {
        content.to_string()
    } else {
        text.to_owned()
    }
}

/// The parser of one Claude Code run.
#[derive(Debug)]
struct ClaudeParser {
    /// What the stream has shown.
    progress: Progress,
    /// The model calls of the run, each counted once.
    usage: UsageTally,
    /// The cost of the run the result line reports; none until it comes.
    total_cost_usd: Option<f64>,
    /// The newest reading of each window the stream has told.
    windows: BTreeMap<LimitWindow, LimitReading>,
    /// The calls of the run that have not ended.
    calls: Calls,
}

impl ClaudeParser {
    /// The steps the blocks of a turn show; the result of a call is also told as the end of its call.
    fn blocks(&mut self, blocks: Vec<Block>) -> Vec<ActivityEvent> {
        let mut events = Vec::new();
        for block in blocks {
            match block {
                Block::Text { text } => events.extend(text_event(&text)),
                Block::ToolUse { id, name, input } => {
                    self.calls.open(id.as_deref(), events.len());
                    events.push(tool_activity(&name, &input));
                }
                Block::ToolResult {
                    tool_use_id,
                    is_error,
                    content,
                } => {
                    let answer = (is_error == Some(true)).then(|| answer_text(&content));
                    let result = result_of(answer.as_deref());
                    match self.calls.close(tool_use_id.as_deref(), result.clone()) {
                        Closed::Paired => {}
                        // A result the stream repeats: its first one told it all.
                        Closed::Repeated => continue,
                        Closed::NeverOpened => {
                            if let Some(id) = &tool_use_id {
                                // The stream did not show the call: the runtime records a step that says so with its end.
                                let call = ActivityEvent::ToolCall {
                                    name: "tool".to_owned(),
                                    summary: format!("call {id}, whose start the stream did not show"),
                                };
                                // A result the stream repeats, after others or not: its first one told it all.
                                if self.calls.tell_unseen_once(Some(id), &call, &result) == Closed::Repeated {
                                    continue;
                                }
                                self.calls.end_unseen(call, result);
                            }
                        }
                    }
                    if let Some(answer) = answer {
                        events.push(ActivityEvent::Error(answer));
                    }
                }
                Block::Other => {}
            }
        }
        events
    }

    /// The steps one line shows.
    fn read_line(&mut self, line: &str) -> Result<Vec<ActivityEvent>, OutputError> {
        let Some(event) = read_event::<Event>(line)? else {
            return Ok(Vec::new());
        };
        match event {
            Event::System(System {
                subtype: Some(SystemSubtype::Init),
                session_id,
                model,
            }) => {
                // An empty ID names no session; refusing it would drop the event.
                if let Some(id) = session_id.filter(|id| !id.is_empty()) {
                    self.progress.note_session(line, &id)?;
                }
                let model = model.unwrap_or_default();
                Ok(vec![ActivityEvent::Info(format!("session started, model {model}"))])
            }
            Event::Assistant(Turn { message }) => {
                // A model call that tells no usage is kept as a call that tells nothing, so that the call before it is
                // not told as the last one. A message without an ID is its own call.
                let id = message
                    .id
                    .unwrap_or_else(|| format!("{ANONYMOUS_CALL}{}", self.usage.calls()));
                self.usage
                    .record(id, message.usage.map_or_else(CallUsage::default, ClaudeUsage::call));
                Ok(self.blocks(parse_blocks(line, message.content)?))
            }
            Event::User(Turn { message }) => Ok(self.blocks(parse_blocks(line, message.content)?)),
            Event::Result(finish) => {
                // An empty ID names no session; refusing it would lose the outcome below.
                if let Some(id) = finish.session_id.as_deref().filter(|id| !id.is_empty()) {
                    self.progress.note_session(line, id)?;
                }
                self.progress.stream = if finish.subtype.as_deref() == Some(MAX_TURNS_SUBTYPE) {
                    StreamOutcome::TurnLimit
                } else if finish.failed() {
                    StreamOutcome::Failed
                } else {
                    StreamOutcome::Succeeded
                };
                if finish.failed() {
                    self.progress.note_refusal(line);
                }
                let mut events: Vec<ActivityEvent> = Vec::new();
                for message in &finish.errors {
                    self.progress.note_error_line(message);
                    events.push(ActivityEvent::Error(message.clone()));
                }
                events.push(ActivityEvent::Info(finish.summary()));
                self.progress.final_message = finish.result.filter(|text| !text.trim().is_empty());
                // The result's usage is the total of the run, never a context: only its output tokens and its cost are
                // taken from it.
                self.usage.report_written(finish.usage.and_then(|usage| usage.output));
                self.total_cost_usd = finish.total_cost_usd;
                Ok(events)
            }
            Event::RateLimitEvent(window) => {
                // Only a refusal is kept: an allowed window of every turn would push the lines of the error out of the tail.
                if let Some(unified) = window
                    .rate_limit_info
                    .as_ref()
                    .and_then(|info| info.unified_windows.as_ref())
                {
                    for reading in readings_of(unified) {
                        self.windows.insert(reading.window(), reading);
                    }
                }
                if window.rejected() {
                    self.progress.note_error_line(line);
                    self.progress.note_refusal(line);
                }
                Ok(Vec::new())
            }
            Event::System(_) | Event::Other => Ok(Vec::new()),
        }
    }
}

impl OutputParser for ClaudeParser {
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

    fn take_unseen_ends(&mut self) -> Vec<UnseenEnd> {
        self.calls.take_unseen()
    }

    fn unfinished(&self) -> Vec<EmittedCall> {
        self.calls.unfinished()
    }

    fn usage(&self) -> RunUsage {
        RunUsage {
            cost_usd: self.total_cost_usd,
            ..self.usage.usage()
        }
    }

    fn readings(&self) -> Vec<LimitReading> {
        self.windows.values().copied().collect()
    }

    fn latest_context(&self) -> Option<u64> {
        self.usage.latest_context()
    }

    fn finish(self: Box<Self>, stderr: &str, tail_lines: NonZeroU32) -> RunOutput {
        self.progress.finish(stderr, tail_lines)
    }
}
