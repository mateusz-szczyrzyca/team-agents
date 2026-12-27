//! The contract every model CLI adapter implements: build a run from a typed request, turn the CLI's output into
//! typed activity events, and extract the final message, the session ID and the error tail.
//!
//! The adapters (`claude`, `codex`, `agy`, `opencode`) are pure: they never spawn a process, read a file or look at
//! the clock. [`CliAdapter::build_run`] returns a [`RunSpec`] — what to start and which files to lay down first —
//! and the runtime carries it out; the runtime feeds the CLI's stdout line by line into an [`OutputParser`] and its
//! stderr at the end. So an adapter is tested with strings alone.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{AbsolutePath, CliArgs, CommandLine, EnvName, InvalidValue, ModelName, Program, ValueRule};
use crate::kinds::CliKind;
use crate::limit_reading::LimitReading;
use crate::protocol::{Client, ControlAction};

/// Longest session ID, in bytes: the bound of a model name.
const MAX_SESSION_ID_LEN: usize = 200;

/// Longest part of an unreadable line that an [`OutputError`] keeps, in characters.
const MAX_ERROR_LINE_CHARS: usize = 200;

/// The ID of a CLI's conversation, with which a run is resumed: 1 to 200 bytes without whitespace or control
/// characters. Refused, with the [`ValueRule`] it breaks: the empty text, a longer one, whitespace and control
/// characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

/// Checks that `text` is a session ID.
fn check_session_id(text: &str) -> Result<(), InvalidValue> {
    let refuse = |rule| InvalidValue {
        what: "session ID",
        value: text.to_owned(),
        rule,
    };
    if text.is_empty() {
        return Err(refuse(ValueRule::Empty));
    }
    if text.len() > MAX_SESSION_ID_LEN {
        return Err(refuse(ValueRule::TooLong {
            max: MAX_SESSION_ID_LEN,
        }));
    }
    match text.chars().find(|c| c.is_control() || c.is_whitespace()) {
        Some(c) => Err(refuse(ValueRule::ForbiddenChar(c))),
        None => Ok(()),
    }
}

impl SessionId {
    /// The ID's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for SessionId {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        check_session_id(text)?;
        Ok(Self(text.to_owned()))
    }
}

impl TryFrom<String> for SessionId {
    type Error = InvalidValue;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        check_session_id(&text)?;
        Ok(Self(text))
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

/// An MCP server a run is given. Its text, as `Display`, `FromStr` and `IntoStaticStr` give it, is its name in the
/// CLI's MCP configuration.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    strum::Display,
    strum::EnumString,
    strum::EnumIter,
    strum::IntoStaticStr,
)]
pub enum McpServerKind {
    /// The shared bus of the team, `agentbus serve`.
    #[strum(serialize = "agentbus")]
    Agentbus,
    /// Serena, which finds code through language servers.
    #[strum(serialize = "serena")]
    Serena,
}

/// Starting a conversation or going on with one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunMode {
    /// A new conversation. `session_id` is an ID the harness made up: a CLI that lets the caller choose it (Claude
    /// Code) uses it, the others ignore it and report their own in [`RunOutput::session_id`].
    New {
        /// The ID to give the conversation, where the CLI takes one.
        session_id: SessionId,
    },
    /// The next turn of an earlier conversation.
    Resume {
        /// The conversation to go on with.
        session_id: SessionId,
    },
}

/// What the runtime asks an adapter to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    /// The CLI's program, from the configuration.
    pub program: Program,
    /// The model to run; without one the CLI runs its default.
    pub model: Option<ModelName>,
    /// The agent's extra arguments from the configuration, added as they are.
    pub extra_args: CliArgs,
    /// A new conversation or the next turn of one.
    pub mode: RunMode,
    /// The prompt of this turn, complete.
    pub prompt: String,
    /// The directory the CLI runs in: the task's worktree.
    pub working_dir: AbsolutePath,
    /// A directory of the run for the files the adapter lays down outside the worktree (MCP configuration,
    /// settings). It exists when the run starts.
    pub run_dir: AbsolutePath,
    /// The MCP servers the run is given, each kind at most once; none for a run without any.
    pub mcp_servers: BTreeMap<McpServerKind, CommandLine>,
    /// The model's context window in tokens, from the agent's `context`; `None` leaves the CLI what it knows. Only
    /// [`RunSpec`]s made by a CLI whose configuration takes a window use it.
    pub context: Option<u64>,
    /// The most tokens the model writes in one answer, from the agent's `output`; given next to `context` to a CLI that
    /// requires both (opencode). `None` leaves that CLI the fallback of its own.
    pub output: Option<u64>,
}

/// A file to write before the CLI starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFile {
    /// Where to write it.
    pub path: AbsolutePath,
    /// What to write.
    pub content: String,
}

/// What to start: the result of [`CliAdapter::build_run`].
///
/// It holds no secret: secrets reach the CLI through the environment the runtime itself starts the CLI with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSpec {
    /// The program to start.
    pub program: Program,
    /// Its arguments, each one argument: never joined, never through a shell.
    pub args: Vec<String>,
    /// Variables added to the environment the runtime starts the CLI with.
    pub env: BTreeMap<EnvName, String>,
    /// The directory to start it in.
    pub working_dir: AbsolutePath,
    /// The files to write first, in order.
    pub files: Vec<RunFile>,
    /// Paths, relative to `working_dir`, that the runtime keeps out of git in the worktree (a file the adapter laid
    /// down inside it), so that the agent never commits them.
    pub worktree_excludes: Vec<String>,
}

/// Why an adapter cannot build a run. Each variant names its cause; the CLI is the one the adapter is for.
#[derive(Debug, thiserror::Error)]
pub enum BuildRunError {
    /// The JSON content of a file of the run could not be produced.
    #[error("cannot produce the JSON of {path:?} for a {kind} run", path = .path.as_path())]
    Json {
        /// The CLI the run is for.
        kind: CliKind,
        /// The file whose content could not be produced.
        path: AbsolutePath,
        /// What the serializer refused.
        #[source]
        source: serde_json::Error,
    },
    /// The path of a file of the run is not a valid absolute path.
    #[error("a {kind} run has an invalid file path")]
    Path {
        /// The CLI the run is for.
        kind: CliKind,
        /// Which rule the path breaks.
        #[source]
        source: InvalidValue,
    },
    /// The CLI has no way to be given this MCP server.
    #[error("a {kind} run cannot be given the {server} MCP server")]
    UnsupportedMcpServer {
        /// The CLI the run is for.
        kind: CliKind,
        /// The server it cannot take.
        server: McpServerKind,
    },
}

/// One step of a run, as the activity log shows it. The runtime adds the time and cuts long texts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityEvent {
    /// A message of the agent.
    Text(String),
    /// A shell command the agent runs: its command line.
    Command(String),
    /// A file the agent changes.
    FileEdit {
        /// The file, as the CLI names it.
        path: String,
    },
    /// A call of an agentbus tool.
    BusCall {
        /// The tool.
        tool: String,
        /// Its arguments, as the CLI shows them.
        arguments: String,
    },
    /// A call of any other tool.
    ToolCall {
        /// The tool.
        name: String,
        /// What it is asked to do, in a line.
        summary: String,
    },
    /// A call that ended: the command or tool call is the step `call` of the run, and the CLI recorded how it ended. A
    /// parser never returns this; the runtime makes it from a parser's [`CallEnd`] once it knows the call's step.
    Ended {
        /// The number of the step that shows the call.
        call: NonZeroU32,
        /// The call, shortened to a line, so that the end tells which call it is without the step at hand.
        label: String,
        /// What the CLI recorded of its end.
        result: CallResult,
    },
    /// An error the CLI reports or a tool call that failed.
    Error(String),
    /// Metadata of the run: the model, the session.
    Info(String),
    /// The human used a control on the task: what was done and by which client.
    Control {
        /// Which control.
        action: ControlAction,
        /// Who used it.
        by: Client,
    },
}

/// How a call of the agent ended, as far as its CLI says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    /// The call ended and the CLI does not call it failed.
    Ok,
    /// The call failed: a command with a non-zero exit code, a tool call the CLI marks as an error.
    Failed,
}

impl CallOutcome {
    /// The word the history, `--json` and the log use for the outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
        }
    }
}

/// What a CLI recorded of the end of one call. A field the CLI does not record is `None`, never a made-up value: only
/// Codex records the exit code of a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallResult {
    /// Whether the call failed.
    pub outcome: CallOutcome,
    /// The exit code of a command, when the CLI records it.
    pub exit_code: Option<i64>,
    /// How long the call took, when the CLI records it.
    pub duration: Option<Duration>,
    /// The first line of the error or output of a failed call, when the CLI gives one.
    pub failure: Option<String>,
}

/// The end of a call whose start the stream never showed, with the call as far as the end tells it. The runtime records
/// the call as a step of its own, then its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnseenEnd {
    /// The call the end tells of.
    pub call: ActivityEvent,
    /// How it ended.
    pub result: CallResult,
}

/// A call as a parser counts it: the position of its step among the steps the parser has returned from
/// [`OutputParser::push_line`], from 0. The runtime turns it into the number of the step it recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct EmittedCall(pub u64);

/// The end of a call a parser has shown, to be recorded as the result of its step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEnd {
    /// The call that ended.
    pub call: EmittedCall,
    /// How it ended.
    pub result: CallResult,
}

/// Why a line of the CLI's output cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum OutputCause {
    /// The line is not JSON, though the CLI writes JSON lines.
    #[error("not JSON")]
    Json(#[from] serde_json::Error),
    /// The line is JSON of a shape the adapter does not know: an unknown event type or a missing field.
    #[error("not a known event")]
    Unrecognized,
    /// The line carries a session ID that breaks the rule of [`SessionId`].
    #[error("invalid session ID")]
    SessionId(#[from] InvalidValue),
    /// The stream has more unfinished steps open at once than the adapter keeps; the line that would open one more is
    /// dropped, so that a stream that never closes its steps cannot grow the parser's memory without bound.
    #[error("too many unfinished steps")]
    TooManyOpenSteps,
}

/// A line of the CLI's output the parser could not read. The run goes on: the runtime logs it once and feeds the
/// next line.
#[derive(Debug, thiserror::Error)]
#[error("cannot read a line of CLI output: {line:?}")]
pub struct OutputError {
    /// The line, cut after 200 characters.
    line: String,
    /// What was wrong with it.
    #[source]
    cause: OutputCause,
}

impl OutputError {
    /// An error for `line`, which is kept cut after 200 characters.
    #[must_use]
    pub fn new(line: &str, cause: impl Into<OutputCause>) -> Self {
        Self {
            line: line.chars().take(MAX_ERROR_LINE_CHARS).collect(),
            cause: cause.into(),
        }
    }

    /// The line, cut after 200 characters.
    #[must_use]
    pub fn line(&self) -> &str {
        &self.line
    }

    /// What was wrong with the line.
    #[must_use]
    pub fn cause(&self) -> &OutputCause {
        &self.cause
    }
}

/// The last lines of a run's error output: what the runtime reads to recognise a quota or a rate limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ErrorTail(
    /// Original bounded message lines used to classify the run's end.
    Vec<String>,
    /// Structured provider evidence without changing those classifier inputs.
    Option<crate::decide::refusal::Description>,
);

impl ErrorTail {
    /// The last `lines` non-blank lines of `text`, trimmed, oldest first.
    #[must_use]
    pub fn from_text(text: &str, lines: NonZeroU32) -> Self {
        let mut last: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .rev()
            .zip(0..lines.get())
            .map(|(line, _)| line.to_owned())
            .collect();
        last.reverse();
        Self(last, None)
    }

    /// Attaches the structured evidence read by the CLI adapter.
    #[must_use]
    pub fn with_refusal(mut self, description: Option<crate::decide::refusal::Description>) -> Self {
        self.1 = description;
        self
    }

    /// Structured evidence retained alongside the original message lines.
    #[must_use]
    pub fn refusal(&self) -> Option<&crate::decide::refusal::Description> {
        self.1.as_ref()
    }

    /// The lines, oldest first.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.0
    }

    /// Whether there is no line.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What the CLI's own stream says about how the run ended; the exit status is the runtime's to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamOutcome {
    /// The stream ended with a successful result.
    Succeeded,
    /// The stream ended with a result that reports an error, whatever the exit status.
    Failed,
    /// The CLI exhausted its per-run turn budget; the session can continue.
    TurnLimit,
    /// The stream has no result: the run was killed or the CLI broke off.
    Incomplete,
}

/// What an adapter extracts from a finished run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// The agent's final message, which ends with its `STATUS:` line; none when the run produced none.
    pub final_message: Option<String>,
    /// The conversation's ID as the CLI reported it; none when it did not.
    pub session_id: Option<SessionId>,
    /// How the stream says the run ended.
    pub stream: StreamOutcome,
    /// The last lines of the error output.
    pub error_tail: ErrorTail,
}

/// What a run's stream tells of the size of its context and of what it cost. Each part is `None` where the CLI does
/// not tell it: a size is never estimated, so a missing number reads as "not told" and never as zero.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunUsage {
    /// Tokens of the context of the run's first model call; none when the stream does not show one.
    pub first_context: Option<u64>,
    /// Tokens of the context of the run's last model call; none when the stream does not show one.
    pub last_context: Option<u64>,
    /// Output tokens the model wrote over the run, summed over its model calls without counting one call twice.
    pub tokens_written: Option<u64>,
    /// The cost in US dollars the CLI reported, summed over its steps; none when the CLI does not report one.
    pub cost_usd: Option<f64>,
}

/// Reads the output of one run. Made by [`CliAdapter::parser`], one per run: it may keep what it has seen.
pub trait OutputParser: Send {
    /// The latest session observed in the stream, available before the run ends.
    /// Parsers without session notifications return none.
    fn session(&self) -> Option<&SessionId> {
        None
    }

    /// Reads one line of the CLI's stdout and returns the steps it shows, none for a line that shows no step.
    ///
    /// # Errors
    /// [`OutputError`] for a line that is not what the CLI writes; the parser stays usable.
    fn push_line(&mut self, line: &str) -> Result<Vec<ActivityEvent>, OutputError>;

    /// The calls that ended in the line [`OutputParser::push_line`] read last, each once. Their calls were returned by
    /// that line or an earlier one; an end whose call the stream never showed is not told. Parsers of CLIs that record
    /// no end return none.
    fn take_ends(&mut self) -> Vec<CallEnd> {
        Vec::new()
    }

    /// The ends, in the line [`OutputParser::push_line`] read last, of calls the stream never showed. Parsers of CLIs
    /// that record no end return none.
    fn take_unseen_ends(&mut self) -> Vec<UnseenEnd> {
        Vec::new()
    }

    /// The calls the stream has shown and not seen end, oldest first; read it when the stream is over to tell the calls
    /// that never ended. Parsers of CLIs that record no end return none.
    fn unfinished(&self) -> Vec<EmittedCall> {
        Vec::new()
    }

    /// What the stream has shown of the run's size and cost so far; read it before [`OutputParser::finish`] consumes
    /// the parser. Parsers that read no usage return the default, which tells nothing.
    fn usage(&self) -> RunUsage {
        RunUsage::default()
    }

    /// The latest reading the stream gave of each rate-limit window of the account, at most one per window, in the
    /// order of [`crate::limit_reading::LimitWindow`]; read it before [`OutputParser::finish`] consumes the parser.
    /// Parsers of CLIs that report no limits return none.
    fn readings(&self) -> Vec<LimitReading> {
        Vec::new()
    }

    /// The context in tokens of the latest model call that told one, available while the run goes on. Parsers that read
    /// no usage, and CLIs that tell no context, return none.
    fn latest_context(&self) -> Option<u64> {
        None
    }

    /// Ends the run: the final message, the session ID and the error tail, from what the stream showed and the
    /// CLI's stderr. `tail_lines` is how many lines of the error output the tail keeps.
    fn finish(self: Box<Self>, stderr: &str, tail_lines: NonZeroU32) -> RunOutput;
}

/// What the runtime needs of a model CLI. Pure: an adapter never spawns anything.
pub trait CliAdapter: Send + Sync {
    /// The CLI this adapter is for.
    fn kind(&self) -> CliKind;

    /// What to start for `request`.
    ///
    /// # Errors
    /// [`BuildRunError`] when a file of the run cannot be produced.
    fn build_run(&self, request: &RunRequest) -> Result<RunSpec, BuildRunError>;

    /// Builds a run with the configured turn budget. CLIs without such a limit keep their normal command.
    ///
    /// # Errors
    /// [`BuildRunError`] when a file of the run cannot be produced.
    fn build_run_with_max_turns(&self, request: &RunRequest, _max_turns: NonZeroU32) -> Result<RunSpec, BuildRunError> {
        self.build_run(request)
    }

    /// A new parser for the output of one run. It is a trait object because the CLI is chosen at run time, from
    /// the configuration.
    fn parser(&self) -> Box<dyn OutputParser>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(text: &str, lines: u32) -> Vec<String> {
        ErrorTail::from_text(text, NonZeroU32::new(lines).unwrap())
            .lines()
            .to_vec()
    }

    // Rule: a session ID is 1 to 200 bytes without whitespace or control characters.
    #[test]
    fn session_ids_follow_their_rule() {
        for text in [
            "a",
            "0a1b2c3d-1111-2222-3333-444455556666",
            "ses_01HZ",
            "żółw",
            &"x".repeat(MAX_SESSION_ID_LEN),
        ] {
            let id: SessionId = text.parse().unwrap();
            assert_eq!(id.as_str(), text);
            assert_eq!(id.to_string(), text);
            assert_eq!(SessionId::try_from(text.to_owned()).unwrap(), id);
            assert_eq!(String::from(id), text);
        }
        let refused = [
            ("", ValueRule::Empty),
            (" ", ValueRule::ForbiddenChar(' ')),
            ("a b", ValueRule::ForbiddenChar(' ')),
            ("a\n", ValueRule::ForbiddenChar('\n')),
            ("a\0", ValueRule::ForbiddenChar('\0')),
            ("a\u{a0}b", ValueRule::ForbiddenChar('\u{a0}')),
        ];
        for (text, rule) in refused {
            let err = text.parse::<SessionId>().unwrap_err();
            assert_eq!(
                (err.what, err.value.as_str(), err.rule),
                ("session ID", text, rule),
                "{text:?}"
            );
        }
        let long = "x".repeat(MAX_SESSION_ID_LEN + 1);
        let err = long.parse::<SessionId>().unwrap_err();
        assert_eq!(
            err.rule,
            ValueRule::TooLong {
                max: MAX_SESSION_ID_LEN
            }
        );
    }

    #[test]
    fn session_ids_go_through_json_as_text_and_are_checked_there() {
        let id: SessionId = "ses_1".parse().unwrap();

        assert_eq!(serde_json::to_string(&id).unwrap(), "\"ses_1\"");
        assert_eq!(serde_json::from_str::<SessionId>("\"ses_1\"").unwrap(), id);
        for json in ["\"a b\"", "\"\""] {
            let err = serde_json::from_str::<SessionId>(json).unwrap_err();
            assert_eq!(err.classify(), serde_json::error::Category::Data, "{json}");
        }
    }

    #[test]
    fn mcp_server_kinds_have_their_texts() {
        use strum::IntoEnumIterator;

        let table = [(McpServerKind::Agentbus, "agentbus"), (McpServerKind::Serena, "serena")];

        assert_eq!(McpServerKind::iter().collect::<Vec<_>>(), table.map(|(kind, _)| kind));
        for (kind, text) in table {
            assert_eq!(kind.to_string(), text);
            assert_eq!(<&'static str>::from(kind), text);
            assert_eq!(text.parse::<McpServerKind>(), Ok(kind));
        }
        assert_eq!("bus".parse::<McpServerKind>(), Err(strum::ParseError::VariantNotFound));
        assert_eq!(
            "Agentbus".parse::<McpServerKind>(),
            Err(strum::ParseError::VariantNotFound)
        );
    }

    // Rule: the tail is the last non-blank lines, trimmed, oldest first.
    #[test]
    fn the_error_tail_keeps_the_last_lines() {
        let text = "one\ntwo\n  three  \n\n\nfour\n";

        assert_eq!(tail(text, 2), ["three", "four"]);
        assert_eq!(tail(text, 4), ["one", "two", "three", "four"]);
        assert_eq!(tail(text, 30), ["one", "two", "three", "four"]);
        assert_eq!(tail(text, 1), ["four"]);
    }

    #[test]
    fn the_error_tail_of_nothing_is_empty() {
        for text in ["", "\n", "  \n \t\n"] {
            let tail = ErrorTail::from_text(text, NonZeroU32::MIN);
            assert!(tail.is_empty(), "{text:?}");
            assert_eq!(tail, ErrorTail::default());
        }
        assert!(!ErrorTail::from_text("x", NonZeroU32::MIN).is_empty());
    }

    #[test]
    fn the_error_tail_handles_other_line_endings_and_non_ascii() {
        assert_eq!(tail("a\r\nżółć\r\n日本語", 2), ["żółć", "日本語"]);
    }

    // Rule: a huge line does not become a huge error; the cut never splits a character.
    #[test]
    fn an_output_error_keeps_a_cut_line_and_its_cause() {
        let line = "ż".repeat(MAX_ERROR_LINE_CHARS + 50);

        let err = OutputError::new(&line, OutputCause::Unrecognized);

        assert_eq!(err.line(), "ż".repeat(MAX_ERROR_LINE_CHARS));
        assert!(matches!(err.cause(), OutputCause::Unrecognized));
        assert_eq!(OutputError::new("short", OutputCause::Unrecognized).line(), "short");
    }

    // Rule: a typed cause converts into the output cause and stays the error's source.
    #[test]
    fn an_output_error_keeps_the_typed_source_of_its_cause() {
        let json = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        let invalid = "a b".parse::<SessionId>().unwrap_err();

        let from_json = OutputError::new("{", json);
        let from_session = OutputError::new("session: a b", invalid);

        assert!(matches!(from_json.cause(), OutputCause::Json(e) if e.classify() == serde_json::error::Category::Eof));
        assert!(matches!(
            from_session.cause(),
            OutputCause::SessionId(e) if e.rule == ValueRule::ForbiddenChar(' ')
        ));
        let source = std::error::Error::source(&from_json).and_then(|s| s.downcast_ref::<OutputCause>());
        assert!(matches!(source, Some(OutputCause::Json(_))));
    }

    // Rule: a build error names the CLI and the cause, and keeps the typed error under it.
    #[test]
    fn a_build_error_names_its_cli_and_keeps_its_source() {
        let invalid = AbsolutePath::try_from("relative".to_owned()).unwrap_err();
        let err = BuildRunError::Path {
            kind: CliKind::Codex,
            source: invalid,
        };
        assert!(err.to_string().contains("codex"), "{err}");
        let source = std::error::Error::source(&err).and_then(|s| s.downcast_ref::<InvalidValue>());
        assert_eq!(source.map(|e| e.rule), Some(ValueRule::NotAbsolute));

        let err = BuildRunError::UnsupportedMcpServer {
            kind: CliKind::Opencode,
            server: McpServerKind::Serena,
        };
        let text = err.to_string();
        assert!(text.contains("opencode") && text.contains("serena"), "{text}");
    }
}
