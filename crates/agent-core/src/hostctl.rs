//! The configuration, the requests and the replies of `agent hostctl`: the host service that carries out a fixed set
//! of verbs for a sandboxed supervisor. Pure: no I/O here; the service and its client are in the `agent` crate.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The configuration of `agent hostctl`, read from `hostctl.toml`, which the human writes. The client never sends a
/// value: every value here is fixed by the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfig {
    /// The socket the service listens on; its directory is made 0700 and the socket 0600.
    socket: PathBuf,
    /// The `AGENTS_HOME` whose `agent.sock` and `control.token` the service uses.
    agents_home: PathBuf,
    /// The units that `restart` restarts, in this order.
    units: Vec<String>,
    /// The git URL or path of the origin that `rebuild` fetches `main` from; `None` when `hostctl.toml` names none, and
    /// then `rebuild` is refused.
    origin: Option<String>,
    /// The value of the removed `clone` key when the file still has it; `rebuild` never reads it, `serve` notes it once.
    ignored_clone: Option<String>,
    /// The image name; the built images are tagged `main-<sha>`, `latest` and `previous`.
    image: String,
    /// The build command, run in an export of the fetched commit with the new image name in `IMAGE`; never empty.
    build: Vec<String>,
    /// The notify command, given the path of a file with the title and the text; never empty.
    notify: Vec<String>,
    /// How many minutes `restart` waits for the blockers to clear; at least one.
    wait_minutes: u32,
    /// How many restarts an hour are admitted; more are refused.
    restarts_per_hour: u32,
    /// Whether `restart --force` is accepted.
    allow_force: bool,
}

/// Why a `hostctl.toml` could not be read.
#[derive(Debug, Error)]
pub enum HostConfigError {
    /// The file is not valid TOML, has a key the configuration does not know, or lacks a key.
    #[error("invalid hostctl configuration")]
    Parse {
        /// The parser's reason, with the line and the column.
        #[source]
        source: toml::de::Error,
    },
    /// The socket path starts with `%t`, and the runtime directory is not known.
    #[error("the socket path {socket:?} starts with %t, and the runtime directory is not set")]
    NoRuntimeDir {
        /// The socket path as the file has it.
        socket: String,
    },
    /// A command that must run has no word in it.
    #[error("{key} names no command: give the program and its arguments")]
    EmptyCommand {
        /// The key of the empty list.
        key: &'static str,
    },
    /// `wait_minutes` is zero, so `restart` would never wait for the blockers to clear.
    #[error("wait_minutes must be at least 1")]
    NoWaitTime,
    /// `restarts_per_hour` is zero, so every restart would be refused.
    #[error("restarts_per_hour must be at least 1")]
    NoRestartRate,
    /// `units` names no unit, so a restart would restart nothing.
    #[error("units must name at least one unit")]
    NoUnits,
    /// `origin` starts with `-`, so git would read it as an option of its command, not as the origin.
    #[error("origin {origin:?} must not start with -: give a git URL or a path")]
    BadOrigin {
        /// The origin as the file has it.
        origin: String,
    },
}

impl HostConfig {
    /// The socket the service listens on.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The `AGENTS_HOME` whose `agent.sock` and `control.token` the service uses.
    #[must_use]
    pub fn agents_home(&self) -> &Path {
        &self.agents_home
    }

    /// The units that `restart` restarts, in this order.
    #[must_use]
    pub fn units(&self) -> &[String] {
        &self.units
    }

    /// The origin that `rebuild` fetches `main` from; `None` when `hostctl.toml` names none.
    #[must_use]
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }

    /// The value of the removed `clone` key, when the file still has it; `rebuild` never reads it.
    #[must_use]
    pub fn ignored_clone(&self) -> Option<&str> {
        self.ignored_clone.as_deref()
    }

    /// The image name; the built images are tagged `main-<sha>`, `latest` and `previous`.
    #[must_use]
    pub fn image(&self) -> &str {
        &self.image
    }

    /// The build command, never empty.
    #[must_use]
    pub fn build(&self) -> &[String] {
        &self.build
    }

    /// The notify command, never empty.
    #[must_use]
    pub fn notify(&self) -> &[String] {
        &self.notify
    }

    /// The minutes `restart` waits for the blockers to clear; at least one.
    #[must_use]
    pub fn wait_minutes(&self) -> u32 {
        self.wait_minutes
    }

    /// The restarts admitted an hour; at least one.
    #[must_use]
    pub fn restarts_per_hour(&self) -> u32 {
        self.restarts_per_hour
    }

    /// Whether `restart --force` is accepted.
    #[must_use]
    pub fn allow_force(&self) -> bool {
        self.allow_force
    }

    /// Reads a configuration from the text of `hostctl.toml`. A socket path that starts with `%t` is taken from
    /// `runtime_dir`, the runtime directory of the session.
    ///
    /// # Errors
    /// [`HostConfigError::Parse`] when the text is not a valid configuration, [`HostConfigError::NoRuntimeDir`] when
    /// the socket path needs the runtime directory and there is none, [`HostConfigError::EmptyCommand`] and
    /// [`HostConfigError::NoWaitTime`] for the values that could not work.
    pub fn from_toml_str(text: &str, runtime_dir: Option<&Path>) -> Result<Self, HostConfigError> {
        let raw: RawHostConfig = toml::from_str(text).map_err(|source| HostConfigError::Parse { source })?;
        let socket = expand_runtime_dir(&raw.socket, runtime_dir)?;
        if raw.build.is_empty() {
            return Err(HostConfigError::EmptyCommand { key: "build" });
        }
        if raw.notify.is_empty() {
            return Err(HostConfigError::EmptyCommand { key: "notify" });
        }
        if raw.wait_minutes == 0 {
            return Err(HostConfigError::NoWaitTime);
        }
        if raw.units.is_empty() {
            return Err(HostConfigError::NoUnits);
        }
        if raw.restarts_per_hour == 0 {
            return Err(HostConfigError::NoRestartRate);
        }
        if let Some(origin) = raw.origin.as_deref().filter(|origin| origin.starts_with('-')) {
            return Err(HostConfigError::BadOrigin {
                origin: origin.to_owned(),
            });
        }
        Ok(Self {
            socket,
            agents_home: raw.agents_home,
            units: raw.units,
            origin: raw.origin.filter(|origin| !origin.is_empty()),
            ignored_clone: raw.clone,
            image: raw.image,
            build: raw.build,
            notify: raw.notify,
            wait_minutes: raw.wait_minutes,
            restarts_per_hour: raw.restarts_per_hour,
            allow_force: raw.allow_force,
        })
    }
}

/// Replaces a leading `%t` in a socket path with the runtime directory; any other path is taken as it is.
fn expand_runtime_dir(socket: &str, runtime_dir: Option<&Path>) -> Result<PathBuf, HostConfigError> {
    let Some(rest) = socket.strip_prefix("%t") else {
        return Ok(PathBuf::from(socket));
    };
    let dir = runtime_dir.ok_or_else(|| HostConfigError::NoRuntimeDir {
        socket: socket.to_owned(),
    })?;
    Ok(dir.join(rest.trim_start_matches('/')))
}

/// The keys of `hostctl.toml` as the file has them; [`HostConfig::from_toml_str`] checks them into a [`HostConfig`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHostConfig {
    /// The socket path, with `%t` for the runtime directory at its start.
    socket: String,
    /// The `AGENTS_HOME` whose `agent.sock` and `control.token` the service uses.
    agents_home: PathBuf,
    /// The units that `restart` restarts, in this order.
    units: Vec<String>,
    /// The origin that `rebuild` fetches `main` from; an empty value is the same as no value.
    origin: Option<String>,
    /// The removed `clone` key, kept readable so that an old file still loads; read and ignored.
    clone: Option<String>,
    /// The image name.
    image: String,
    /// The build command.
    build: Vec<String>,
    /// The notify command.
    notify: Vec<String>,
    /// The minutes `restart` waits for the blockers to clear.
    wait_minutes: u32,
    /// The restarts admitted an hour.
    restarts_per_hour: u32,
    /// Whether `restart --force` is accepted.
    allow_force: bool,
}

/// The most characters a notification title may have.
pub const TITLE_MAX_CHARS: usize = 120;

/// The most bytes a notification text may have.
pub const TEXT_MAX_BYTES: usize = 8 * 1024;

/// The most notifications admitted in an hour by `agent hostctl notify` and by the daemon for a supervisor.
pub const NOTIFY_PER_HOUR: usize = 30;

/// The period that [`NOTIFY_PER_HOUR`] counts in.
pub const HOUR: Duration = Duration::from_secs(3600);

/// Why a notification is refused: its title or its text is outside the bounds, or the title is not one line.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum NotificationError {
    /// The title has more characters than [`TITLE_MAX_CHARS`].
    #[error("the title has {len} characters; the most is {max}")]
    TitleTooLong {
        /// The number of characters the title has.
        len: usize,
        /// The most characters a title may have.
        max: usize,
    },
    /// The text has more bytes than [`TEXT_MAX_BYTES`].
    #[error("the text has {len} bytes; the most is {max}")]
    TextTooLong {
        /// The number of bytes the text has.
        len: usize,
        /// The most bytes a text may have.
        max: usize,
    },
    /// The title has a line break or another control character.
    #[error("the title has a control character; a title is one line of plain text")]
    TitleControl,
    /// The text has a control character other than a line break or a tab, such as NUL or an escape sequence.
    #[error("the text has a control character; a text is plain text with line breaks and tabs only")]
    TextControl,
}

/// Checks a notification's title and text against their bounds.
///
/// # Errors
/// [`NotificationError::TitleTooLong`], [`NotificationError::TitleControl`], [`NotificationError::TextTooLong`] and
/// [`NotificationError::TextControl`], in that order of checks.
pub fn check_notification(title: &str, text: &str) -> Result<(), NotificationError> {
    let title_len = title.chars().count();
    if title_len > TITLE_MAX_CHARS {
        return Err(NotificationError::TitleTooLong {
            len: title_len,
            max: TITLE_MAX_CHARS,
        });
    }
    if title.chars().any(char::is_control) {
        return Err(NotificationError::TitleControl);
    }
    if text.len() > TEXT_MAX_BYTES {
        return Err(NotificationError::TextTooLong {
            len: text.len(),
            max: TEXT_MAX_BYTES,
        });
    }
    // Line breaks (LF, and CR of CRLF) and tabs are plain text; any other control character is not.
    if text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
        return Err(NotificationError::TextControl);
    }
    Ok(())
}

/// How many requests may be admitted in a period, for the requests that the service limits (the notifications).
#[derive(Debug)]
pub struct RateLimit {
    /// How many requests the period admits.
    limit: usize,
    /// The length of the period.
    period: Duration,
    /// The instants at which the admitted requests came, the oldest first.
    admitted: VecDeque<Instant>,
}

impl RateLimit {
    /// A limit that admits `limit` requests in every `period`.
    #[must_use]
    pub fn new(limit: usize, period: Duration) -> Self {
        Self {
            limit,
            period,
            admitted: VecDeque::new(),
        }
    }

    /// Whether a request that comes at `now` would be admitted; nothing is recorded, so a check does not use up a
    /// request. A restart asks this when it is admitted, and [`RateLimit::admit`] when it runs.
    #[must_use]
    pub fn has_room(&mut self, now: Instant) -> bool {
        self.forget_before(now);
        self.admitted.len() < self.limit
    }

    /// Admits a request that comes at `now` if fewer than `limit` requests were admitted in the `period` before it, and
    /// records it; a refused request is not recorded.
    pub fn admit(&mut self, now: Instant) -> bool {
        if !self.has_room(now) {
            return false;
        }
        self.admitted.push_back(now);
        true
    }

    /// Drops the requests that came a whole period or more before `now`: they are out of the window. `duration_since`
    /// gives zero for an instant that is later than `now`, which keeps it in.
    fn forget_before(&mut self, now: Instant) {
        while let Some(&oldest) = self.admitted.front() {
            if now.duration_since(oldest) < self.period {
                break;
            }
            self.admitted.pop_front();
        }
    }
}

/// The verbs of `agent hostctl` that the service carries out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostVerb {
    /// Asks the daemon what it is and what a restart would cut now.
    Status,
    /// Notifies the human: a file with the title and the text is given to the notify command.
    Notify,
    /// Restarts the daemon's units once no blocker would be cut, or at once when the daemon does not answer.
    Restart,
    /// Fetches `main` of the pinned origin, builds and tags the image, then restarts the daemon and prunes old images.
    Rebuild,
    /// Shows the host: load, CPU, memory, disk and the services. It reads only, and it takes no slot.
    Host,
}

impl HostVerb {
    /// The verb as it is written in a request, in the log and in a refusal.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Notify => "notify",
            Self::Restart => "restart",
            Self::Rebuild => "rebuild",
            Self::Host => "host",
        }
    }
}

/// A request on the service's socket: one JSON line that names the verb and gives its values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostRequest {
    /// Asks what the daemon is and what a restart would cut now; it changes nothing.
    Status {
        /// Who asks, as free text: the service logs it and does nothing else with it.
        #[serde(default)]
        from: String,
    },
    /// Notifies the human; the title and the text are checked against their bounds first.
    Notify {
        /// The title, one line of at most [`TITLE_MAX_CHARS`] characters.
        title: String,
        /// The text, of at most [`TEXT_MAX_BYTES`] bytes.
        text: String,
        /// Who asks, as free text: the service logs it and does nothing else with it.
        #[serde(default)]
        from: String,
    },
    /// Restarts the daemon's units, waiting for the blockers to clear unless `mode` is [`RestartMode::Force`].
    Restart {
        /// Whether the blockers are waited for; `force` is refused unless the configuration allows it.
        #[serde(default)]
        mode: RestartMode,
        /// Who asks, as free text: the service logs it and notifies the human with it.
        #[serde(default)]
        from: String,
    },
    /// Rebuilds the image from `origin/main` and restarts the daemon on it. It takes no values: the origin, the image and
    /// the build command are the configuration's.
    Rebuild {
        /// Whether the restart after the build waits for the blockers; `force` is refused unless the configuration
        /// allows it. A waiting rebuild is written without it, as before the field existed, so a service of an older
        /// version, which refuses unknown fields, still reads it.
        #[serde(default, skip_serializing_if = "RestartMode::is_wait")]
        mode: RestartMode,
        /// Who asks, as free text: the service logs it and notifies the human with it.
        #[serde(default)]
        from: String,
    },
    /// Asks for the host report: load, CPU, memory, disk and the services. It changes nothing on the host.
    Host {
        /// Who asks, as free text: the service logs it and does nothing else with it.
        #[serde(default)]
        from: String,
    },
}

/// How a restart treats the blockers: it waits for them to clear, or it restarts at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartMode {
    /// Waits until no blocker would be cut, up to `wait_minutes`; the default.
    #[default]
    Wait,
    /// Restarts at once, cutting whatever runs; accepted only when the configuration sets `allow_force`.
    Force,
}

impl RestartMode {
    /// Whether this is [`RestartMode::Wait`], the default, which a request leaves out when it is written.
    #[must_use]
    pub fn is_wait(&self) -> bool {
        *self == Self::Wait
    }
}

impl HostRequest {
    /// The verb of this request.
    #[must_use]
    pub fn verb(&self) -> HostVerb {
        match self {
            Self::Status { .. } => HostVerb::Status,
            Self::Notify { .. } => HostVerb::Notify,
            Self::Restart { .. } => HostVerb::Restart,
            Self::Rebuild { .. } => HostVerb::Rebuild,
            Self::Host { .. } => HostVerb::Host,
        }
    }

    /// Who asks, as the request says it.
    #[must_use]
    pub fn from(&self) -> &str {
        match self {
            Self::Status { from }
            | Self::Notify { from, .. }
            | Self::Restart { from, .. }
            | Self::Rebuild { from, .. }
            | Self::Host { from } => from,
        }
    }
}

/// What came of a request: carried out, refused for now, or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOutcome {
    /// The request was carried out.
    Done,
    /// The request is not carried out now (another one runs, or a limit is reached); it may be asked again later.
    Refused,
    /// The request was not valid, or it could not be carried out.
    Failed,
}

/// The service's answer to a request: one JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostReply {
    /// What came of the request.
    pub outcome: HostOutcome,
    /// What the client prints: the result, or the reason for a refusal or a failure.
    pub text: String,
}

/// The load averages of the host in units of "runnable tasks", and its CPU count.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadFacts {
    /// The load average of the last minute.
    pub one: f64,
    /// The load average of the last five minutes.
    pub five: f64,
    /// The load average of the last fifteen minutes.
    pub fifteen: f64,
    /// How many CPUs the host has (`std::thread::available_parallelism`).
    pub cpus: u32,
}

/// A split of the CPU time over one sample window, in per cent, and the processes blocked on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuFacts {
    /// Work, IRQ and stolen time together, in per cent of the window.
    pub busy_percent: f64,
    /// Idle time, in per cent of the window.
    pub idle_percent: f64,
    /// Time waiting on disk, in per cent of the window.
    pub wait_percent: f64,
    /// Processes that were blocked on disk when the window ended.
    pub blocked: u32,
    /// How long the sample window was, in whole seconds, for the headline.
    pub sample_seconds: u32,
}

/// The memory of the host in GiB.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryFacts {
    /// Memory in use.
    pub used_gib: f64,
    /// Memory installed.
    pub total_gib: f64,
    /// Memory that allocation can still take without swapping.
    pub available_gib: f64,
    /// Swap in use.
    pub swap_used_gib: f64,
    /// Swap configured.
    pub swap_total_gib: f64,
}

/// The filesystem that holds `AGENTS_HOME`, in GiB and per cent of use.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskFacts {
    /// Space still free on the filesystem.
    pub free_gib: f64,
    /// The size of the filesystem.
    pub size_gib: f64,
    /// How much of the filesystem is in use, in per cent.
    pub used_percent: f64,
}

/// The running image and the commit of `origin`'s `main`, for the `live` section.
///
/// Each half is read on its own: one that cannot be read is named in the report and the other still
/// shows. `origin` is [`None`] when `hostctl.toml` names no origin, so there is nothing to compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFacts {
    /// The tag of the running image (`main-<sha>`), from `podman image inspect`, or why it could not
    /// be read.
    pub running: Result<String, String>,
    /// The commit of `origin`'s `main` and whether the running image is at it, or why it could not be
    /// read; [`None`] when the configuration names no origin.
    pub origin: Option<Result<String, String>>,
}

/// The holder of the machine's test lock, for the `test lock` section.
///
/// Only the holder's own label, the task id it names and the age of the lock file leave the reader;
/// the directory it runs in and everything else of the lock file stay out of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestLockFacts {
    /// The holder, or [`None`] when there is no lock file and the lock is free.
    pub holder: Option<TestLockHolder>,
}

/// The holder of the machine's test lock as the report shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestLockHolder {
    /// The label the holder wrote (`label=<label>`).
    pub label: String,
    /// The task id named in the holder's `dir=` line, when it names one.
    pub task: Option<String>,
    /// How many whole minutes ago the lock file was last written.
    pub minutes: u64,
}

/// One size of the `sizes` section, in GiB.
#[derive(Debug, Clone, PartialEq)]
pub struct SizeFacts {
    /// The size in GiB.
    pub gib: f64,
    /// Whether the whole size was counted; `false` when the walk hit its bound, so the size is a lower
    /// bound and the report prints `more than`.
    pub complete: bool,
}

/// The size of the build directory and of the history of `AGENTS_HOME`, for the `sizes` section.
#[derive(Debug, Clone, PartialEq)]
pub struct SizesFacts {
    /// The `verify/` directory of `AGENTS_HOME`, where the gate's build directories live.
    pub verify: SizeFacts,
    /// `history.db` and `history.db-wal` of `AGENTS_HOME` together.
    pub history: SizeFacts,
    /// How many whole minutes ago the sizes were measured.
    pub measured_minutes: u64,
}

/// The facts the host report adds besides load, CPU, memory, disk and the services: what runs live,
/// who holds the test lock and how big the build directory and the history are.
///
/// Like [`HostFacts`], one [`Result`] per section: `Ok` is readable, `Err` names what could not be
/// read. [`host_report_with`] turns it into the report's text.
#[derive(Debug, Clone, PartialEq)]
pub struct HostInstallFacts {
    /// The running image and `origin/main`.
    pub live: Result<LiveFacts, String>,
    /// The holder of the machine's test lock.
    pub test_lock: Result<TestLockFacts, String>,
    /// The size of the build directory and of the history.
    pub sizes: Result<SizesFacts, String>,
}

/// One of the processes of the host that used the most CPU over the sample window, largest first.
#[derive(Debug, Clone, PartialEq)]
pub struct TopCpuProcess {
    /// The program name, from `/proc/<pid>/comm`, trimmed.
    pub comm: String,
    /// CPU time over the window, in per cent of one processor, like `top`.
    pub cpu_percent: f64,
    /// The task the process works for, when its command line or working directory names one.
    pub task: Option<String>,
}

/// One of the processes of the host that wrote the most to disk over the sample window, largest first.
#[derive(Debug, Clone, PartialEq)]
pub struct TopDiskProcess {
    /// The program name, from `/proc/<pid>/comm`, trimmed.
    pub comm: String,
    /// Bytes written over the window, in MB per second.
    pub mb_written: f64,
    /// The task the process works for, when its command line or working directory names one.
    pub task: Option<String>,
}

/// The processes of the host that used the most CPU and wrote the most to disk over the sample window,
/// and how many other processes could not be read and were skipped.
#[derive(Debug, Clone, PartialEq)]
pub struct TopProcesses {
    /// The processes with the most CPU ticks, at most five and largest first.
    pub cpu: Vec<TopCpuProcess>,
    /// The processes that wrote the most bytes to disk, at most five and largest first.
    pub disk: Vec<TopDiskProcess>,
    /// How many processes were skipped because their stat, io or comm could not be read.
    pub unreadable: u32,
}

/// The facts of the host, one [`Result`] per section: `Ok` is readable, `Err` names what could not be read.
///
/// It is plain data on purpose: [`host_report`] turns it into the answer's text, and every value comes
/// from the readers of `agent-runtime`'s `host_facts` module.
#[derive(Debug, Clone, PartialEq)]
pub struct HostFacts {
    /// Load averages and CPU count.
    pub load: Result<LoadFacts, String>,
    /// CPU time split and blocked processes over the sample window.
    pub cpu: Result<CpuFacts, String>,
    /// Memory and swap.
    pub memory: Result<MemoryFacts, String>,
    /// The filesystem of `AGENTS_HOME`.
    pub disk: Result<DiskFacts, String>,
    /// One ready-to-print line per unit, `agent-hostctl` included, or why the services could not be read.
    pub services: Result<Vec<String>, String>,
    /// The processes with the most CPU and disk writes over the same sample window, or why they could
    /// not be read.
    pub top: Result<TopProcesses, String>,
}

/// The answer's text is at most this many bytes: the room keeps it as a host action's detail, and that keeps more.
pub const HOST_REPORT_MAX_BYTES: usize = 4096;

/// What a cut text ends with, so the reader knows the answer is not complete.
const CUT_SUFFIX: &str = "… (cut at 4096 bytes)";

/// The line of a section that could not be read: what failed, and the reason in one line.
fn not_readable(section: &str, reason: &str) -> String {
    format!("{section}: not readable ({reason})")
}

/// The lines of the sections before `services`: load, CPU, memory and disk.
fn head_lines(facts: &HostFacts) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    match &facts.load {
        Ok(facts) => lines.push(format!(
            "load: 1m {:.2} 5m {:.2} 15m {:.2} · cpus {}",
            facts.one, facts.five, facts.fifteen, facts.cpus
        )),
        Err(reason) => lines.push(not_readable("load", reason)),
    }
    match &facts.cpu {
        Ok(facts) => lines.push(format!(
            "cpu over {} s: busy {:.1}% · idle {:.1}% · waiting on disk {:.1}% · blocked on disk {} processes",
            facts.sample_seconds, facts.busy_percent, facts.idle_percent, facts.wait_percent, facts.blocked
        )),
        Err(reason) => lines.push(not_readable("cpu", reason)),
    }
    match &facts.top {
        Ok(top) => {
            if !top.cpu.is_empty() {
                lines.push("top cpu:".into());
                for process in &top.cpu {
                    let task = task_part(process.task.as_deref());
                    lines.push(format!("{} {:.1}% cpu{task}", process.comm, process.cpu_percent));
                }
            }
            if !top.disk.is_empty() {
                lines.push("top disk writes:".into());
                for process in &top.disk {
                    let task = task_part(process.task.as_deref());
                    lines.push(format!("{} {:.2} MB/s written{task}", process.comm, process.mb_written));
                }
            }
            if top.unreadable > 0 {
                lines.push(format!("processes: {} not readable", top.unreadable));
            }
        }
        Err(reason) => lines.push(not_readable("top processes", reason)),
    }
    match &facts.memory {
        Ok(facts) => lines.push(format!(
            "memory: {:.2} of {:.2} GiB used, {:.2} GiB available · swap {:.2} of {:.2} GiB used",
            facts.used_gib, facts.total_gib, facts.available_gib, facts.swap_used_gib, facts.swap_total_gib
        )),
        Err(reason) => lines.push(not_readable("memory", reason)),
    }
    match &facts.disk {
        Ok(facts) => lines.push(format!(
            "disk: {:.2} GiB free of {:.2} GiB ({:.1}% used) on the filesystem of AGENTS_HOME",
            facts.free_gib, facts.size_gib, facts.used_percent
        )),
        Err(reason) => lines.push(not_readable("disk", reason)),
    }
    lines
}

/// The lines of the `services` section: its header and one line per unit, or the reason it could not
/// be read.
fn services_lines(facts: &HostFacts) -> Vec<String> {
    match &facts.services {
        Ok(units) => {
            let mut lines = vec![String::from("services:")];
            lines.extend(units.iter().cloned());
            lines
        }
        Err(reason) => vec![not_readable("services", reason)],
    }
}

/// Formats the host facts into the answer's text: the sections in their order, an unread section named
/// and the others kept, cut at [`HOST_REPORT_MAX_BYTES`] bytes.
///
/// # Errors
/// Never returns an error: a section that cannot be read is named in the text.
#[must_use]
pub fn host_report(facts: &HostFacts) -> String {
    let mut lines = head_lines(facts);
    lines.extend(services_lines(facts));
    cut_to_bound(lines.join("\n"))
}

/// The `live` line: the running image tag and `origin/main`, each half on its own.
fn live_line(facts: &LiveFacts) -> String {
    let running = match &facts.running {
        Ok(tag) => tag.clone(),
        Err(reason) => format!("not readable ({reason})"),
    };
    let origin = match (&facts.running, &facts.origin) {
        (_, None) => String::from("origin not set"),
        (_, Some(Err(reason))) => format!("origin/main not readable ({reason})"),
        // Without the running tag there is nothing to compare, so the origin's commit stands alone.
        (Err(_), Some(Ok(sha))) => format!("origin/main {sha}"),
        (Ok(tag), Some(Ok(sha))) => format!("origin/main {sha} ({})", relation(tag, sha)),
    };
    format!("live {running} · {origin}")
}

/// Whether the running image's tag is at the commit `origin/main` names: `same` when the tag's short
/// sha is a prefix of the origin's commit, `ahead` otherwise.
fn relation(tag: &str, origin: &str) -> &'static str {
    let short = tag.strip_prefix("main-").unwrap_or(tag);
    if !short.is_empty() && origin.starts_with(short) {
        "same"
    } else {
        "ahead"
    }
}

/// The `test lock` line: the holder with its label, the task id it names and the age, or `free`.
fn test_lock_line(facts: &TestLockFacts) -> String {
    let Some(holder) = &facts.holder else {
        return String::from("test lock: free");
    };
    let task = holder
        .task
        .as_ref()
        .map_or(String::new(), |task| format!(" task {task}"));
    format!("test lock: held by {}{task} for {} min", holder.label, holder.minutes)
}

/// The `sizes` line: the build directory and the history, and how long ago they were measured.
fn sizes_line(facts: &SizesFacts) -> String {
    format!(
        "sizes: verify {} · history {} · measured {} min ago",
        size_text(&facts.verify),
        size_text(&facts.history),
        facts.measured_minutes
    )
}

/// One size in GiB, or `more than <gib> GiB (not all counted)` when the walk hit its bound.
fn size_text(size: &SizeFacts) -> String {
    if size.complete {
        format!("{:.2} GiB", size.gib)
    } else {
        format!("more than {:.2} GiB (not all counted)", size.gib)
    }
}

/// Formats the host facts and the install facts into the answer's text: the same sections as
/// [`host_report`], plus `live`, `test lock` and `sizes` between `disk` and `services`, cut at
/// [`HOST_REPORT_MAX_BYTES`] bytes.
///
/// # Errors
/// Never returns an error: a section that cannot be read is named in the text.
#[must_use]
pub fn host_report_with(facts: &HostFacts, install: &HostInstallFacts) -> String {
    let mut lines = head_lines(facts);
    match &install.live {
        Ok(live) => lines.push(live_line(live)),
        Err(reason) => lines.push(not_readable("live", reason)),
    }
    match &install.test_lock {
        Ok(lock) => lines.push(test_lock_line(lock)),
        Err(reason) => lines.push(not_readable("test lock", reason)),
    }
    match &install.sizes {
        Ok(sizes) => lines.push(sizes_line(sizes)),
        Err(reason) => lines.push(not_readable("sizes", reason)),
    }
    lines.extend(services_lines(facts));
    cut_to_bound(lines.join("\n"))
}

/// Builds the ` [task <id>]` part of a top line, empty without a task.
fn task_part(task: Option<&str>) -> String {
    task.map(|task| format!(" [task {task}]")).unwrap_or_default()
}

/// Cuts a text at [`HOST_REPORT_MAX_BYTES`] bytes at the end of the last whole line that fits, with
/// [`CUT_SUFFIX`] on a line of its own.
fn cut_to_bound(text: String) -> String {
    if text.len() <= HOST_REPORT_MAX_BYTES {
        return text;
    }
    let budget = HOST_REPORT_MAX_BYTES - CUT_SUFFIX.len();
    // The whole lines that fit the budget, each with its newline: the head before the notice ends in
    // a whole line, so the notice stands on a line of its own. A text with no whole line inside the
    // budget is cut to the notice alone.
    let mut body = String::new();
    for line in text.lines() {
        if body.len() + line.len() + 1 > budget {
            break;
        }
        body.push_str(line);
        body.push('\n');
    }
    format!("{body}{CUT_SUFFIX}")
}

#[cfg(test)]
mod tests;
