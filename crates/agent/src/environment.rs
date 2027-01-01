//! What a command reads from the process's environment, once, at its start.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::{AbsolutePath, CommandLine, InvalidValue, PublicationMode};
use agent_core::local_time::Zone;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::{HOME_VARIABLE, Home, PROMPTS_DIR_VARIABLE};
use time::error::IndeterminateOffset;
use time::{OffsetDateTime, UtcOffset};

/// The names of the variables that name an editor, in the order they are tried.
const EDITOR_VARIABLES: [&str; 2] = ["VISUAL", "EDITOR"];

/// The environment variables a command uses, and the machine's offset from UTC.
#[derive(Debug, Clone)]
pub(crate) struct Environment {
    /// `AGENTS_HOME`, as the process has it.
    home: Option<OsString>,
    /// `AGENTS_PROMPTS_DIR`, as the process has it.
    prompts_dir: Option<OsString>,
    /// The directory the process runs in, or why it could not be told.
    directory: Result<PathBuf, Arc<io::Error>>,
    /// `VISUAL` and `EDITOR`, as the process has them, the first that is set and not blank.
    editor: Option<OsString>,
    /// The machine's offset from UTC, or UTC when the system cannot say.
    local_offset: UtcOffset,
    /// Why the offset is UTC, when it is for that reason.
    offset_error: Option<IndeterminateOffset>,
    /// The zone the times a person reads in this process are written in.
    zone: Zone,
    /// Whether the zone of the process is one the system knows: when it is not, a time sent to the daemon is marked UTC.
    zone_known: bool,
    /// How the team of the run this process belongs to publishes its items, as `AGENT_PUBLICATION` told it: the commit
    /// guard judges a merge only for the mode that publishes each item from its branch of its own.
    publication: PublicationMode,
    /// Whether this process is the bus the daemon hosts for a sandboxed run, as `AGENT_HOSTED_BUS` tells it: only such a
    /// bus reads the protected creation records of its worktrees.
    hosted_bus: bool,
}

/// The environment variable the daemon sets for the bus it hosts; the value `1` marks a hosted bus.
pub(crate) const HOSTED_BUS_VARIABLE: &str = "AGENT_HOSTED_BUS";

/// The machine's offset from UTC at `at`, or nothing when the machine cannot tell it: the zone then shows UTC, marked.
fn system_offset_at(at: OffsetDateTime) -> Option<UtcOffset> {
    // A failure is the specified fallback of `Zone::Lookup`, which marks the time as UTC; the reason is not kept.
    UtcOffset::local_offset_at(at).ok()
}

/// A lookup for a process whose `TZ` or `/etc/localtime` does not name a known zone: every moment falls back to UTC, marked.
pub(crate) const fn unknown_offset_at(_at: OffsetDateTime) -> Option<UtcOffset> {
    None
}

/// Whether the zone of the process is one the system knows. glibc reads an unknown `TZ` as UTC without a failure, so the
/// name is checked here: without `TZ` the system's zone is `/etc/localtime`.
fn zone_is_known() -> bool {
    match std::env::var_os("TZ") {
        None => Path::new("/etc/localtime").exists(),
        Some(value) => tz_is_known(&value),
    }
}

/// Whether `value`, a `TZ` the process has, names a zone: a file of the zone database (absolute, or in `TZDIR` or
/// `/usr/share/zoneinfo`), or a POSIX rule such as `UTC0` or `CET-1CEST,M3.5.0,M10.5.0/3`, which has a digit and no
/// leading `:`.
fn tz_is_known(value: &OsStr) -> bool {
    let Some(text) = value.to_str() else {
        return false;
    };
    let (name, colon) = match text.strip_prefix(':') {
        Some(name) => (name, true),
        None => (text, false),
    };
    if name.is_empty() {
        return false;
    }
    if name.starts_with('/') {
        return Path::new(name).is_file();
    }
    let tzdir = std::env::var_os("TZDIR").map_or_else(|| PathBuf::from("/usr/share/zoneinfo"), PathBuf::from);
    if tzdir.join(name).is_file() {
        return true;
    }
    !colon && name.bytes().any(|byte| byte.is_ascii_digit())
}

/// What a run whose environment says `value` — `None` when [`PublicationMode::ENVIRONMENT_VARIABLE`] is absent or is
/// not text — publishes through: the mode is `per-item` only for the value the daemon sets, and every other run —
/// one outside the daemon, or one of this version of the daemon knows nothing else — is an integration run, whose
/// merges keep the judging they have today.
fn publication_of(value: Option<&str>) -> PublicationMode {
    match value {
        Some(PublicationMode::PER_ITEM_VALUE) => PublicationMode::PerItem,
        _ => PublicationMode::Integration,
    }
}

/// Why `AGENTS_HOME` cannot be used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EnvironmentError {
    /// The variable is not set.
    #[error("{HOME_VARIABLE} is not set: it names the directory the harness keeps its files in")]
    NoHome,
    /// The variable is not UTF-8 text.
    #[error("{HOME_VARIABLE} is not UTF-8 text: {value:?}")]
    NotText {
        /// The value.
        value: OsString,
    },
    /// The variable is not an absolute path.
    #[error("{HOME_VARIABLE} must be an absolute path, not {value:?}")]
    NotAbsolute {
        /// The value.
        value: String,
        /// What is wrong with it.
        source: InvalidValue,
    },
    /// The directory the command runs in cannot be found.
    #[error("cannot find the directory the command runs in")]
    NoDirectory(#[source] Arc<io::Error>),
    /// `AGENTS_PROMPTS_DIR` is not UTF-8 text.
    #[error("{PROMPTS_DIR_VARIABLE} is not UTF-8 text: {value:?}")]
    PromptsDirNotText {
        /// The value.
        value: OsString,
    },
    /// `AGENTS_PROMPTS_DIR` is not an absolute path.
    #[error("{PROMPTS_DIR_VARIABLE} must be an absolute path, not {value:?}")]
    PromptsDirNotAbsolute {
        /// The value.
        value: String,
        /// What is wrong with it.
        source: InvalidValue,
    },
}

impl Environment {
    /// The environment of this process.
    ///
    /// Call it at the start of the process, while it has one thread: the system refuses to name the time zone of a
    /// process that has more.
    pub(crate) fn from_process() -> Self {
        // `time` reads `TZ` and the zone database once, while the process has one thread. When they cannot be read or
        // do not name a known zone, every moment falls back to UTC, marked.
        let zone_known = time::util::refresh_tz().is_some() && zone_is_known();
        let zone = if zone_known {
            Zone::Lookup(system_offset_at)
        } else {
            Zone::Lookup(unknown_offset_at)
        };
        let (local_offset, offset_error) = match UtcOffset::current_local_offset() {
            Ok(offset) => (offset, None),
            // UTC is the specified fallback; the daemon logs why.
            Err(error) => (UtcOffset::UTC, Some(error)),
        };
        Self {
            home: std::env::var_os(HOME_VARIABLE),
            prompts_dir: std::env::var_os(PROMPTS_DIR_VARIABLE),
            directory: std::env::current_dir().map_err(Arc::new),
            editor: EDITOR_VARIABLES
                .iter()
                .copied()
                .filter_map(std::env::var_os)
                .find(|value| !value.to_string_lossy().trim().is_empty()),
            local_offset,
            offset_error,
            zone,
            zone_known,
            publication: publication_of(std::env::var(PublicationMode::ENVIRONMENT_VARIABLE).ok().as_deref()),
            hosted_bus: std::env::var_os(HOSTED_BUS_VARIABLE).is_some_and(|value| value == "1"),
        }
    }

    /// An environment whose `AGENTS_HOME` is `home`, in the time zone UTC, with no directory and an integration run.
    #[cfg(test)]
    pub(crate) fn new(home: Option<OsString>) -> Self {
        Self {
            home,
            prompts_dir: None,
            directory: Err(Arc::new(io::Error::from(io::ErrorKind::NotFound))),
            editor: None,
            local_offset: UtcOffset::UTC,
            offset_error: None,
            zone: Zone::Utc,
            zone_known: true,
            publication: PublicationMode::Integration,
            hosted_bus: false,
        }
    }

    /// The same, running in `directory`.
    #[cfg(test)]
    pub(crate) fn in_directory(mut self, directory: PathBuf) -> Self {
        self.directory = Ok(directory);
        self
    }

    /// The same, with `VISUAL` or `EDITOR` set to `editor`.
    #[cfg(test)]
    pub(crate) fn with_editor(mut self, editor: &str) -> Self {
        self.editor = Some(OsString::from(editor));
        self
    }

    /// The same, in `zone`.
    #[cfg(test)]
    pub(crate) const fn with_zone(mut self, zone: Zone) -> Self {
        self.zone = zone;
        self
    }

    /// The same, with `AGENTS_PROMPTS_DIR` set to `dir`.
    #[cfg(test)]
    pub(crate) fn with_prompts_dir(mut self, dir: impl Into<OsString>) -> Self {
        self.prompts_dir = Some(dir.into());
        self
    }

    /// The directory the command runs in.
    ///
    /// # Errors
    /// [`EnvironmentError::NoDirectory`] when the process cannot tell it.
    pub(crate) fn directory(&self) -> Result<&Path, EnvironmentError> {
        self.directory
            .as_deref()
            .map_err(|error| EnvironmentError::NoDirectory(Arc::clone(error)))
    }

    /// The zone the times a person reads in this process are written in: the offset the machine has at each moment, so
    /// a time before a change of summer time has the offset of its day. UTC, marked, when the machine cannot tell it.
    pub(crate) const fn zone(&self) -> Zone {
        self.zone
    }

    /// Whether the zone of the process is one the system knows: when it is not, a time sent to the daemon is marked UTC.
    pub(crate) const fn zone_known(&self) -> bool {
        self.zone_known
    }

    /// The machine's offset from UTC.
    pub(crate) const fn local_offset(&self) -> UtcOffset {
        self.local_offset
    }

    /// Why the offset is UTC although the machine may not be, if that is why.
    pub(crate) const fn offset_error(&self) -> Option<&IndeterminateOffset> {
        self.offset_error.as_ref()
    }

    /// How the team of the run this process belongs to publishes its items: integration for a run nobody told
    /// anything about through [`PublicationMode::ENVIRONMENT_VARIABLE`].
    pub(crate) const fn publication(&self) -> PublicationMode {
        self.publication
    }

    /// Whether this process is a bus the daemon hosts for a sandboxed run, see [`HOSTED_BUS_VARIABLE`].
    pub(crate) const fn hosted_bus(&self) -> bool {
        self.hosted_bus
    }

    /// The home of the harness.
    ///
    /// # Errors
    /// [`EnvironmentError`] when `AGENTS_HOME` is not set, not text or not an absolute path.
    pub(crate) fn home(&self) -> Result<Home, EnvironmentError> {
        let value = self.home.as_ref().ok_or(EnvironmentError::NoHome)?;
        let text = value
            .to_str()
            .ok_or_else(|| EnvironmentError::NotText { value: value.clone() })?;
        let root = AbsolutePath::from_str(text).map_err(|source| EnvironmentError::NotAbsolute {
            value: text.to_owned(),
            source,
        })?;
        Ok(Home::new(&root))
    }

    /// Resolves the directory of the prompt files: `cli_override` (`--prompts-dir`, daemon only; resolved against the
    /// current directory when relative) when given, else `AGENTS_PROMPTS_DIR` when set and non-empty, else
    /// `home.prompts_dir()`.
    ///
    /// # Errors
    /// [`EnvironmentError::NoDirectory`] when `cli_override` is relative and the current directory cannot be found,
    /// [`EnvironmentError::PromptsDirNotText`] when `AGENTS_PROMPTS_DIR` is not UTF-8 text,
    /// [`EnvironmentError::PromptsDirNotAbsolute`] when `AGENTS_PROMPTS_DIR` is not an absolute path.
    pub(crate) fn prompts_dir(&self, home: &Home, cli_override: Option<&Path>) -> Result<PathBuf, EnvironmentError> {
        if let Some(dir) = cli_override {
            if dir.is_absolute() {
                return Ok(dir.to_path_buf());
            }
            return Ok(self.directory()?.join(dir));
        }
        let Some(value) = self.prompts_dir.as_ref().filter(|value| !value.is_empty()) else {
            return Ok(home.prompts_dir());
        };
        let text = value
            .to_str()
            .ok_or_else(|| EnvironmentError::PromptsDirNotText { value: value.clone() })?;
        let dir = AbsolutePath::from_str(text).map_err(|source| EnvironmentError::PromptsDirNotAbsolute {
            value: text.to_owned(),
            source,
        })?;
        Ok(dir.as_path().to_path_buf())
    }
}

impl Environment {
    /// The editor `agent answer` starts: the one `[questions] editor` of the configuration of `home` names, else the one
    /// `VISUAL` or `EDITOR` names (a program and its arguments, split at blanks).
    ///
    /// # Errors
    /// [`EditorError`].
    pub(crate) async fn editor(&self, home: &Home) -> Result<CommandLine, EditorError> {
        let settings = Settings::load(home).await?;
        if let Some(editor) = settings.config.questions().editor.clone() {
            return Ok(editor);
        }
        let text = self
            .editor
            .as_ref()
            .ok_or(EditorError::NoEditor)?
            .to_str()
            .ok_or(EditorError::NotText)?;
        let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        CommandLine::try_from(words).map_err(|source| EditorError::NotACommand {
            text: text.to_owned(),
            source,
        })
    }
}

/// Why no editor can be started.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EditorError {
    /// The settings of the home cannot be read.
    #[error("cannot read the settings to find the editor")]
    Settings(#[from] SettingsError),
    /// No editor is configured or named by the environment.
    #[error(
        "no editor: set `editor` in [questions] of agents.toml, or $VISUAL or $EDITOR, or give your answers in a file with --file"
    )]
    NoEditor,
    /// The variable is not UTF-8 text.
    #[error("$VISUAL or $EDITOR is not UTF-8 text")]
    NotText,
    /// The variable is not a program and its arguments.
    #[error("$VISUAL or $EDITOR, {text:?}, is not a command")]
    NotACommand {
        /// What the variable says.
        text: String,
        /// What is wrong with it.
        source: InvalidValue,
    },
}

#[cfg(test)]
mod tests;

/// Run identity inherited by a command; all three variables are needed before it can be used.
#[derive(Clone, Default)]
pub(crate) struct RunEnvironment {
    /// Raw task identifier, parsed only after matching the daemon home.
    pub(crate) task: Option<OsString>,
    /// Raw credential; never expose it through diagnostics.
    pub(crate) token: Option<OsString>,
    /// Home of the daemon that launched the run.
    pub(crate) home: Option<PathBuf>,
    /// The supervisor's own directory, as `AGENT_SUPERVISOR_DIR` names it: a process inside it is the supervisor,
    /// not a run, and it talks to the daemon through `supervisor.sock`.
    pub(crate) supervisor: Option<PathBuf>,
}

impl std::fmt::Debug for RunEnvironment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RunEnvironment(<redacted>)")
    }
}

impl RunEnvironment {
    /// Captures the inherited run variables and supervisor's directory before connecting to the daemon.
    pub(crate) fn from_process() -> Self {
        let mut environment = Self::read_from(|name| std::env::var_os(name));
        environment.supervisor = std::env::var_os(SUPERVISOR_DIR_VARIABLE)
            .map(PathBuf::from)
            .filter(|dir| !dir.as_os_str().is_empty());
        environment
    }

    /// Captures the three run variables through an injected process-environment lookup.
    pub(crate) fn read_from(mut lookup: impl FnMut(&str) -> Option<OsString>) -> Self {
        Self {
            task: lookup(RUN_TASK_VARIABLE),
            token: lookup(RUN_TOKEN_VARIABLE),
            home: lookup(RUN_HOME_VARIABLE).map(PathBuf::from),
            supervisor: None,
        }
    }
}

/// The directory whose `token` file carries a supervisor's credential, set for the CLI inside a supervisor.
pub(crate) const SUPERVISOR_DIR_VARIABLE: &str = "AGENT_SUPERVISOR_DIR";

/// The task whose run launched the command.
pub(crate) const RUN_TASK_VARIABLE: &str = "AGENT_RUN_TASK";
/// The run credential, which must never appear in diagnostics.
pub(crate) const RUN_TOKEN_VARIABLE: &str = "AGENT_RUN_TOKEN";
/// The daemon home to which the inherited run credential belongs.
pub(crate) const RUN_HOME_VARIABLE: &str = "AGENT_RUN_HOME";

/// Authority of the one model run carrying a supervisor room part.
pub(crate) const ROOM_TURN_VARIABLE: &str = "AGENT_ROOM_TURN";
/// Requests a private stdin handover before sandbox-exec starts the carrying model.
pub(crate) const ROOM_TURN_FROM_STDIN_VARIABLE: &str = "AGENT_ROOM_TURN_FROM_STDIN";
