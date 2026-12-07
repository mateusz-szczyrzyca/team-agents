//! The Codex adapter: `codex exec --json`.
//!
//! Codex takes its MCP servers as `-c key=value` overrides of its configuration; a value is TOML, and a JSON string
//! or array of strings is one. Serena starts its language servers before it answers, so it gets a longer start-up
//! timeout than Codex's default. A resumed run is `codex exec … resume <id> <prompt>`; the session of a new run is the
//! `thread_id` of the stream's first event, since Codex makes up its own.
//!
//! The stream is one JSON object a line: `thread.started`, `turn.started`, `item.started` and `item.completed` (an
//! item is a message, a command, a file change, a tool call, ...), and `turn.completed` or `turn.failed`. The final
//! message is the last message of the turn once the turn has completed.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use agent_core::cli::{
    ActivityEvent, BuildRunError, CallEnd, CallOutcome, CallResult, CliAdapter, EmittedCall, McpServerKind,
    OutputError, OutputParser, RunMode, RunOutput, RunRequest, RunSpec, RunUsage, StreamOutcome, UnseenEnd,
};
use agent_core::kinds::CliKind;
use serde::Deserialize;
use serde_json::Value;

use super::calls::{Calls, Closed, first_line, result_of};
use super::{
    CallUsage, Progress, Server, UsageTally, path_text, read_event, serena_excludes, servers, text_event, tool_activity,
};

pub(crate) mod rollout;

/// How long agentbus may take to answer a call, in seconds: its `wait_for_message` waits for other agents.
const BUS_TOOL_TIMEOUT_SECS: u32 = 900;

/// How long Serena may take to start, in seconds: it starts its language servers first.
const SERENA_STARTUP_TIMEOUT_SECS: u32 = 120;

/// How long Serena may take to answer a call, in seconds.
const SERENA_TOOL_TIMEOUT_SECS: u32 = 300;

/// Serena's name for Codex as its client.
const SERENA_CONTEXT: &str = "codex";

/// The adapter of Codex.
#[derive(Debug, Clone, Copy)]
pub struct CodexAdapter;

/// `value` as a TOML basic string: JSON's escapes are TOML's, but for the one character JSON writes as it is and TOML
/// does not allow, U+007F.
fn toml_string(value: &str) -> String {
    Value::from(value).to_string().replace('\u{7f}', "\\u007f")
}

/// `values` as a TOML array of strings.
fn toml_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| toml_string(value)).collect();
    format!("[{}]", items.join(","))
}

/// The `-c` arguments that give Codex `server`.
fn server_settings(server: &Server) -> Vec<String> {
    let name = server.name();
    let mut settings = vec![
        format!("mcp_servers.{name}.command={}", toml_string(&server.program)),
        format!("mcp_servers.{name}.args={}", toml_array(&server.args)),
    ];
    match server.kind {
        McpServerKind::Agentbus => {
            settings.push(format!("mcp_servers.{name}.tool_timeout_sec={BUS_TOOL_TIMEOUT_SECS}"));
        }
        McpServerKind::Serena => {
            settings.push(format!(
                "mcp_servers.{name}.startup_timeout_sec={SERENA_STARTUP_TIMEOUT_SECS}"
            ));
            settings.push(format!(
                "mcp_servers.{name}.tool_timeout_sec={SERENA_TOOL_TIMEOUT_SECS}"
            ));
        }
    }
    settings
}

impl CliAdapter for CodexAdapter {
    fn kind(&self) -> CliKind {
        CliKind::Codex
    }

    fn build_run(&self, request: &RunRequest) -> Result<RunSpec, BuildRunError> {
        let servers = servers(CliKind::Codex, request, SERENA_CONTEXT)?;
        let mut args: Vec<String> = [
            "exec",
            "--json",
            "--dangerously-bypass-approvals-and-sandbox",
            "-C",
            path_text(CliKind::Codex, request.working_dir.as_path())?,
        ]
        .map(str::to_owned)
        .into();
        for setting in servers.iter().flat_map(server_settings) {
            args.extend(["-c".to_owned(), setting]);
        }
        if let Some(context) = request.context {
            args.extend(["-c".to_owned(), format!("model_context_window={context}")]);
        }
        if let Some(model) = &request.model {
            args.extend(["-m".to_owned(), model.as_str().to_owned()]);
        }
        args.extend(request.extra_args.as_slice().iter().cloned());
        if let RunMode::Resume { session_id } = &request.mode {
            args.extend(["resume".to_owned(), session_id.to_string()]);
        }
        args.push(request.prompt.clone());

        Ok(RunSpec {
            program: request.program.clone(),
            args,
            env: BTreeMap::new(),
            working_dir: request.working_dir.clone(),
            files: Vec::new(),
            worktree_excludes: serena_excludes(&servers),
        })
    }

    fn parser(&self) -> Box<dyn OutputParser> {
        Box::new(CodexParser {
            progress: Progress::new(),
            last_message: None,
            calls: Calls::default(),
            usage: UsageTally::default(),
            turns: 0,
        })
    }
}

/// A line of the stream, by its `type`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum Event {
    /// The conversation exists; names it.
    #[serde(rename = "thread.started")]
    ThreadStarted {
        /// The ID of the conversation, with which a run is resumed.
        thread_id: String,
    },
    /// The agent starts on an item.
    #[serde(rename = "item.started")]
    ItemStarted {
        /// The item.
        item: Item,
    },
    /// The agent is done with an item.
    #[serde(rename = "item.completed")]
    ItemCompleted {
        /// The item.
        item: Item,
    },
    /// The turn ended well.
    #[serde(rename = "turn.completed")]
    TurnCompleted {
        /// The usage of the turn; absent when the stream does not show it.
        usage: Option<TurnUsage>,
    },
    /// The turn failed.
    #[serde(rename = "turn.failed")]
    TurnFailed {
        /// Why.
        error: Failure,
    },
    /// An error of the run; the turn may go on or fail after it.
    #[serde(rename = "error")]
    Error {
        /// What went wrong.
        message: String,
    },
    /// Any other event: `turn.started`, `item.updated`, ...
    #[serde(other)]
    Other,
}

/// Why a turn failed.
#[derive(Debug, Deserialize)]
struct Failure {
    /// What went wrong, as the provider said.
    message: String,
}

/// An item of a turn.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Item {
    /// A message of the agent.
    AgentMessage {
        /// What it says.
        text: String,
    },
    /// A shell command.
    CommandExecution {
        /// The ID with which the item's completion names it.
        id: Option<String>,
        /// The command line.
        command: String,
        /// Its exit code once it ran.
        exit_code: Option<i64>,
        /// What it printed, once it ran.
        aggregated_output: Option<String>,
        /// How it went: `completed`, `failed`, `declined`, ...
        status: Option<String>,
    },
    /// Changes to files.
    FileChange {
        /// The files.
        #[serde(default)]
        changes: Vec<Change>,
        /// How it went: `completed` or `failed`.
        status: Option<String>,
    },
    /// A call of an MCP tool.
    McpToolCall {
        /// The ID with which the item's completion names it.
        id: Option<String>,
        /// How the call went: `completed` or `failed`.
        status: Option<String>,
        /// Why it failed.
        error: Option<Failure>,
        /// The server of the tool.
        server: Option<String>,
        /// The tool.
        tool: String,
        /// Its arguments.
        #[serde(default)]
        arguments: Value,
    },
    /// A web search.
    WebSearch {
        /// What it looks for.
        query: String,
    },
    /// A non-fatal error the agent saw.
    Error {
        /// What went wrong.
        message: String,
    },
    /// Anything else: reasoning, plans, ...
    #[serde(other)]
    Other,
}

/// A change to one file.
#[derive(Debug, Deserialize)]
struct Change {
    /// The file.
    path: String,
}

/// The usage of a turn as Codex reports it.
#[derive(Debug, Deserialize)]
struct TurnUsage {
    /// Tokens the model wrote in the turn.
    output_tokens: Option<u64>,
}

/// The parser of one Codex run.
#[derive(Debug)]
struct CodexParser {
    /// What the stream has shown.
    progress: Progress,
    /// The turns of the run that report their usage, in the order of the stream. Codex's input counts are not a
    /// context size: they are summed over the turn's calls, so the context of a turn is not told.
    usage: UsageTally,
    /// How many turns have completed; a turn is counted under its number.
    turns: u64,
    /// The latest message of the agent; it is the final message once the turn completes.
    last_message: Option<String>,
    /// The commands that started and have not ended.
    calls: Calls,
}

/// How a command ended, from what Codex records of it: its exit code, and the first line of its output when it failed.
fn command_result(exit_code: Option<i64>, status: Option<&str>, output: Option<&str>) -> CallResult {
    let failed = exit_code.map_or_else(|| status.is_some_and(|status| status != "completed"), |code| code != 0);
    CallResult {
        outcome: if failed { CallOutcome::Failed } else { CallOutcome::Ok },
        exit_code,
        duration: None,
        failure: output.filter(|_| failed).and_then(first_line),
    }
}

/// The step of a call of the tool `tool` of the MCP server `server`.
fn mcp_call(server: Option<String>, tool: String, arguments: &Value) -> ActivityEvent {
    let name = match server {
        Some(server) => format!("{server}.{tool}"),
        None => tool,
    };
    tool_activity(&name, arguments)
}

impl CodexParser {
    /// The steps an item that just started shows.
    fn started(&mut self, item: Item) -> Vec<ActivityEvent> {
        match item {
            Item::CommandExecution { id, command, .. } => {
                self.calls.open(id.as_deref(), 0);
                vec![ActivityEvent::Command(command)]
            }
            Item::McpToolCall {
                id,
                server,
                tool,
                arguments,
                ..
            } => {
                self.calls.open(id.as_deref(), 0);
                vec![mcp_call(server, tool, &arguments)]
            }
            // The other items show their step when they complete.
            Item::AgentMessage { .. }
            | Item::FileChange { .. }
            | Item::WebSearch { .. }
            | Item::Error { .. }
            | Item::Other => Vec::new(),
        }
    }

    /// The steps an item that was just completed shows; remembers the agent's message.
    fn completed(&mut self, item: Item) -> Vec<ActivityEvent> {
        match item {
            Item::AgentMessage { text } => {
                let event = text_event(&text);
                self.last_message = Some(text);
                event.into_iter().collect()
            }
            Item::CommandExecution {
                id,
                command,
                exit_code,
                aggregated_output,
                status,
            } => {
                let result = command_result(exit_code, status.as_deref(), aggregated_output.as_deref());
                let mut events = Vec::new();
                match self.calls.close(id.as_deref(), result.clone()) {
                    Closed::Paired => {}
                    // A completion the stream repeats: its first one told it all.
                    Closed::Repeated => return events,
                    Closed::NeverOpened => {
                        // The stream did not show the start of this command: the runtime records it with its end.
                        let call = ActivityEvent::Command(command.clone());
                        // A completion the stream repeats, after others or not: its first one told it all.
                        if self.calls.tell_unseen_once(id.as_deref(), &call, &result) == Closed::Repeated {
                            return events;
                        }
                        self.calls.end_unseen(call, result);
                    }
                }
                if let Some(code) = exit_code.filter(|code| *code != 0) {
                    events.push(ActivityEvent::Error(format!("exit {code}: {command}")));
                }
                events
            }
            Item::FileChange { changes, status } => {
                let failure = status.filter(|status| status != "completed");
                changes
                    .into_iter()
                    .enumerate()
                    .map(|(position, change)| {
                        self.calls.end_here(position, result_of(failure.as_deref()));
                        ActivityEvent::FileEdit { path: change.path }
                    })
                    .collect()
            }
            Item::McpToolCall {
                id,
                status,
                error,
                server,
                tool,
                arguments,
            } => {
                let failure = error
                    .map(|error| error.message)
                    .or_else(|| status.filter(|status| status != "completed"));
                let result = result_of(failure.as_deref());
                match self.calls.close(id.as_deref(), result.clone()) {
                    Closed::Paired | Closed::Repeated => Vec::new(),
                    Closed::NeverOpened => {
                        let call = mcp_call(server, tool, &arguments);
                        // The step shows a summary of the arguments: the whole arguments tell two calls apart.
                        if self
                            .calls
                            .tell_unseen_once(id.as_deref(), &(&call, &arguments), &result)
                            == Closed::Repeated
                        {
                            return Vec::new();
                        }
                        self.calls.end_here(0, result);
                        vec![call]
                    }
                }
            }
            Item::WebSearch { query } => {
                self.calls.end_here(0, result_of(None));
                vec![ActivityEvent::ToolCall {
                    name: "web_search".to_owned(),
                    summary: query,
                }]
            }
            Item::Error { message } => vec![ActivityEvent::Error(message)],
            Item::Other => Vec::new(),
        }
    }

    /// An error that ends or may end the run: its message is a step and a line of the error tail.
    fn failure(&mut self, message: String, line: &str) -> Vec<ActivityEvent> {
        self.progress.note_error_line(&message);
        self.progress.note_refusal(line);
        vec![ActivityEvent::Error(message)]
    }
}

impl CodexParser {
    /// The steps one line shows.
    fn read_line(&mut self, line: &str) -> Result<Vec<ActivityEvent>, OutputError> {
        let Some(event) = read_event::<Event>(line)? else {
            return Ok(Vec::new());
        };
        Ok(match event {
            Event::ThreadStarted { thread_id } => {
                self.progress.note_session(line, &thread_id)?;
                vec![ActivityEvent::Info(format!("session started {thread_id}"))]
            }
            Event::ItemStarted { item } => self.started(item),
            Event::ItemCompleted { item } => self.completed(item),
            Event::TurnCompleted { usage } => {
                let written = usage.and_then(|usage| usage.output_tokens);
                self.usage.record(
                    format!("turn {}", self.turns),
                    CallUsage {
                        context: None,
                        written,
                        cost: None,
                    },
                );
                self.turns += 1;
                self.progress.stream = StreamOutcome::Succeeded;
                self.progress.final_message = self.last_message.take().filter(|text| !text.trim().is_empty());
                Vec::new()
            }
            Event::TurnFailed { error } => {
                self.progress.stream = StreamOutcome::Failed;
                self.failure(error.message, line)
            }
            Event::Error { message } => self.failure(message, line),
            Event::Other => Vec::new(),
        })
    }
}

impl OutputParser for CodexParser {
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
        self.usage.usage()
    }

    fn latest_context(&self) -> Option<u64> {
        self.usage.latest_context()
    }

    fn finish(self: Box<Self>, stderr: &str, tail_lines: NonZeroU32) -> RunOutput {
        self.progress.finish(stderr, tail_lines)
    }
}
