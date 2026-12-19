//! Pure cgroup v2 decisions for per-run resource limits (controllers, control-file lines, own-cgroup check, run names,
//! and cgroupfs/procfs parsers without I/O).

use std::num::ParseIntError;

use thiserror::Error;

use crate::ids::{RunId, TaskId};

#[cfg(test)]
mod tests;

/// Bytes in one mebibyte (MiB).
pub const BYTES_PER_MIB: u64 = 1024 * 1024;
/// Microseconds in one `cpu.max` period (`100_000` us = 100 ms); `100` percent equals one CPU.
pub const CPU_PERIOD_US: u64 = 100_000;
/// Microseconds of CPU quota per percentage point over [`CPU_PERIOD_US`].
pub const CPU_QUOTA_PER_PERCENT_US: u64 = 1_000;

const _: () = assert!(
    CPU_QUOTA_PER_PERCENT_US * 100 == CPU_PERIOD_US,
    "100 percent must equal one full CPU period"
);

/// Per-run resource limits applied through cgroup v2 (`0` means no limit).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunLimits {
    /// Memory limit in MiB (`memory.max`; also sets `memory.swap.max = 0` and `memory.oom.group = 1`).
    pub memory_max_mib: u64,
    /// CPU quota as a percentage of one CPU (`cpu.max = "<percent * 1000> 100000"`; `100` is one CPU).
    pub cpu_percent: u64,
    /// Maximum number of processes and threads (`pids.max`).
    pub tasks_max: u64,
}

/// A cgroup v2 controller that run limits can require.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Controller {
    /// Memory controller (`memory.max`, `memory.swap.max`, `memory.oom.group`).
    Memory,
    /// CPU controller (`cpu.max`).
    Cpu,
    /// Process and thread count controller (`pids.max`).
    Pids,
}

impl Controller {
    /// Canonical cgroup v2 controller name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Cpu => "cpu",
            Self::Pids => "pids",
        }
    }

    /// Formats `controllers` as a `cgroup.subtree_control` enable line (e.g. `"+memory +cpu +pids\n"`), or empty.
    #[must_use]
    pub fn enable_line(controllers: &[Self]) -> String {
        if controllers.is_empty() {
            return String::new();
        }
        let joined = controllers
            .iter()
            .map(|c| format!("+{}", c.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        format!("{joined}\n")
    }
}

/// One cgroup v2 control file and the exact text to write into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitFile {
    /// File name inside the run's cgroup directory (e.g. `memory.max`).
    pub name: &'static str,
    /// Exact content to write, terminated with a newline.
    pub value: String,
}

/// Why [`RunLimits::limit_files`] could not format a limit value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LimitFormatError {
    /// Multiplying `memory_max_mib` by [`BYTES_PER_MIB`] overflowed `u64`.
    #[error("memory limit {mib} MiB overflows u64 bytes")]
    MemoryOverflow {
        /// Configured MiB value that overflowed.
        mib: u64,
    },
    /// Multiplying `cpu_percent` by [`CPU_QUOTA_PER_PERCENT_US`] overflowed `u64`.
    #[error("cpu limit {percent}% overflows u64 microseconds")]
    CpuOverflow {
        /// Configured percentage value that overflowed.
        percent: u64,
    },
}

impl RunLimits {
    /// Whether no limit is configured (all three values are `0`).
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.memory_max_mib == 0 && self.cpu_percent == 0 && self.tasks_max == 0
    }

    /// Human-readable summary of the active limits (`"none"` when all three are `0`).
    #[must_use]
    pub fn summary(self) -> String {
        let mut parts = Vec::with_capacity(3);
        if self.memory_max_mib > 0 {
            parts.push(format!("memory={} MiB", self.memory_max_mib));
        }
        if self.cpu_percent > 0 {
            parts.push(format!("cpu={}%", self.cpu_percent));
        }
        if self.tasks_max > 0 {
            parts.push(format!("tasks={}", self.tasks_max));
        }
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    }

    /// Controllers required by the non-zero limits, in deterministic order (`memory`, `cpu`, `pids`).
    #[must_use]
    pub fn needed_controllers(self) -> Vec<Controller> {
        let mut controllers = Vec::with_capacity(3);
        if self.memory_max_mib > 0 {
            controllers.push(Controller::Memory);
        }
        if self.cpu_percent > 0 {
            controllers.push(Controller::Cpu);
        }
        if self.tasks_max > 0 {
            controllers.push(Controller::Pids);
        }
        controllers
    }

    /// Control files and contents to write for a run cgroup (empty when all three limits are `0`).
    ///
    /// # Errors
    /// [`LimitFormatError::MemoryOverflow`] or [`LimitFormatError::CpuOverflow`] on `u64` overflow.
    pub fn limit_files(self) -> Result<Vec<LimitFile>, LimitFormatError> {
        let mut files = Vec::new();
        if self.memory_max_mib > 0 {
            let bytes = self
                .memory_max_mib
                .checked_mul(BYTES_PER_MIB)
                .ok_or(LimitFormatError::MemoryOverflow {
                    mib: self.memory_max_mib,
                })?;
            files.push(LimitFile {
                name: "memory.max",
                value: format!("{bytes}\n"),
            });
            files.push(LimitFile {
                name: "memory.swap.max",
                value: "0\n".to_owned(),
            });
            files.push(LimitFile {
                name: "memory.oom.group",
                value: "1\n".to_owned(),
            });
        }
        if self.cpu_percent > 0 {
            let quota =
                self.cpu_percent
                    .checked_mul(CPU_QUOTA_PER_PERCENT_US)
                    .ok_or(LimitFormatError::CpuOverflow {
                        percent: self.cpu_percent,
                    })?;
            files.push(LimitFile {
                name: "cpu.max",
                value: format!("{quota} {CPU_PERIOD_US}\n"),
            });
        }
        if self.tasks_max > 0 {
            files.push(LimitFile {
                name: "pids.max",
                value: format!("{}\n", self.tasks_max),
            });
        }
        Ok(files)
    }
}

/// Result of checking whether a cgroup belongs solely to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnCgroup {
    /// Every PID in `cgroup.procs` is the daemon itself or PID 1 (container init).
    Owned,
    /// Other processes share the cgroup.
    Shared {
        /// Number of PIDs in `cgroup.procs` other than `self_pid` and PID `1`.
        other_count: usize,
    },
}

impl OwnCgroup {
    /// Human-readable reason when the cgroup is shared, or `None` when owned.
    #[must_use]
    pub fn shared_reason(self) -> Option<String> {
        match self {
            Self::Owned => None,
            Self::Shared { other_count } => Some(format!(
                "the daemon shares its cgroup with {other_count} other processes"
            )),
        }
    }
}

/// Decides whether `pids` from `<base>/cgroup.procs` belong solely to the daemon (`self_pid`) and PID `1`.
#[must_use]
pub fn check_own_cgroup(pids: &[u32], self_pid: u32) -> OwnCgroup {
    let other_count = pids.iter().filter(|&&pid| pid != self_pid && pid != 1).count();
    if other_count == 0 {
        OwnCgroup::Owned
    } else {
        OwnCgroup::Shared { other_count }
    }
}

/// Builds the unique, single-component directory name for a run's cgroup (`<task>-<run>`).
#[must_use]
pub fn run_cgroup_name(task: &TaskId, run: &RunId) -> String {
    format!("{task}-{run}")
}

/// Why parsing a cgroupfs or procfs text file failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CgroupParseError {
    /// `/proc/self/cgroup` contained no unified cgroup v2 (`0::`) line.
    #[error("no unified cgroup v2 (0::) entry found")]
    MissingUnifiedEntry,
    /// The cgroup path from `/proc/self/cgroup` was not an absolute path without `..` segments.
    #[error("invalid cgroup path {path:?}")]
    InvalidCgroupPath {
        /// Offending path string.
        path: String,
    },
    /// A line in `cgroup.procs` was not a valid `u32` PID.
    #[error("invalid PID {raw:?} in cgroup.procs")]
    InvalidPid {
        /// Offending line.
        raw: String,
        /// Integer parse error.
        #[source]
        source: ParseIntError,
    },
    /// An expected `<key> <value>` entry was absent from an events file.
    #[error("missing key {key:?} in cgroup events file")]
    MissingKey {
        /// Missing key name.
        key: &'static str,
    },
    /// An events file entry had a value that could not be parsed as `u64`.
    #[error("invalid integer value {value:?} for key {key:?}")]
    InvalidCount {
        /// Key whose value was invalid.
        key: &'static str,
        /// Raw value text.
        value: String,
        /// Integer parse error.
        #[source]
        source: ParseIntError,
    },
    /// `cgroup.events` had a `populated` value other than `0` or `1`.
    #[error("invalid populated value {value:?} in cgroup.events")]
    InvalidPopulated {
        /// Raw value text.
        value: String,
    },
}

/// Extracts the unified cgroup v2 path (`0::<path>`) from `/proc/self/cgroup`.
///
/// # Errors
/// [`CgroupParseError::MissingUnifiedEntry`] or [`CgroupParseError::InvalidCgroupPath`].
pub fn parse_proc_self_cgroup(text: &str) -> Result<&str, CgroupParseError> {
    let Some(path) = text.lines().find_map(|line| line.strip_prefix("0::")) else {
        return Err(CgroupParseError::MissingUnifiedEntry);
    };
    if !path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return Err(CgroupParseError::InvalidCgroupPath { path: path.to_owned() });
    }
    Ok(path)
}

/// Parses PIDs from `cgroup.procs`, one decimal PID per non-empty line.
///
/// # Errors
/// [`CgroupParseError::InvalidPid`] if any non-empty line is not a valid `u32`.
pub fn parse_cgroup_procs(text: &str) -> Result<Vec<u32>, CgroupParseError> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|raw| {
            raw.parse::<u32>().map_err(|source| CgroupParseError::InvalidPid {
                raw: raw.to_owned(),
                source,
            })
        })
        .collect()
}

/// Returns the controllers in `needed` that are absent from `available_text` (`cgroup.controllers`).
#[must_use]
pub fn missing_controllers(available_text: &str, needed: &[Controller]) -> Vec<Controller> {
    let available: Vec<&str> = available_text.split_ascii_whitespace().collect();
    needed
        .iter()
        .copied()
        .filter(|controller| !available.contains(&controller.as_str()))
        .collect()
}

/// Reads the `populated` flag (`0` or `1`) from `cgroup.events`.
///
/// # Errors
/// [`CgroupParseError::MissingKey`] or [`CgroupParseError::InvalidPopulated`].
pub fn parse_cgroup_populated(text: &str) -> Result<bool, CgroupParseError> {
    for line in text.lines() {
        let mut parts = line.split_ascii_whitespace();
        if parts.next() != Some("populated") {
            continue;
        }
        return match (parts.next(), parts.next()) {
            (Some("0"), None) => Ok(false),
            (Some("1"), None) => Ok(true),
            (other, _) => Err(CgroupParseError::InvalidPopulated {
                value: other.unwrap_or_default().to_owned(),
            }),
        };
    }
    Err(CgroupParseError::MissingKey { key: "populated" })
}

/// Reads a `<key> <u64>` counter from a cgroup v2 events file (e.g. `memory.events`, `pids.events`).
///
/// # Errors
/// [`CgroupParseError::MissingKey`] or [`CgroupParseError::InvalidCount`].
pub fn parse_event_count(text: &str, key: &'static str) -> Result<u64, CgroupParseError> {
    for line in text.lines() {
        let mut parts = line.split_ascii_whitespace();
        if parts.next() != Some(key) {
            continue;
        }
        let raw = parts.next().unwrap_or_default();
        return raw.parse::<u64>().map_err(|source| CgroupParseError::InvalidCount {
            key,
            value: raw.to_owned(),
            source,
        });
    }
    Err(CgroupParseError::MissingKey { key })
}

/// Reads `oom_kill` from `memory.events`.
///
/// # Errors
/// [`CgroupParseError::MissingKey`] or [`CgroupParseError::InvalidCount`].
pub fn parse_memory_oom_kill(text: &str) -> Result<u64, CgroupParseError> {
    parse_event_count(text, "oom_kill")
}

/// Reads `max` from `pids.events`.
///
/// # Errors
/// [`CgroupParseError::MissingKey`] or [`CgroupParseError::InvalidCount`].
pub fn parse_pids_max_events(text: &str) -> Result<u64, CgroupParseError> {
    parse_event_count(text, "max")
}

/// Event counts read from a run cgroup before teardown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunCgroupEvents {
    /// `oom_kill` count from `memory.events`, when readable.
    pub oom_kill: Option<u64>,
    /// `max` count from `pids.events`, when readable.
    pub pids_max: Option<u64>,
}

/// Which configured cgroup resource limit a run hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunLimitHit {
    /// The run ended by a signal while its cgroup's `memory.events` `oom_kill` count went up.
    Memory {
        /// Configured `[limits] run_memory_max_mib`, in MiB.
        limit_mib: u64,
    },
    /// The run's cgroup `pids.events` `max` count went up.
    Processes {
        /// Configured `[limits] run_tasks_max`.
        limit_tasks: u64,
    },
}

impl RunLimitHit {
    /// Human-readable cause sentence shown in the run's end log, task notice, and `agent status <task>`.
    #[must_use]
    pub fn message(self) -> String {
        match self {
            Self::Memory { limit_mib } => format!("the run went over its memory limit of {limit_mib} MiB"),
            Self::Processes { limit_tasks } => format!("the run reached its limit of {limit_tasks} processes"),
        }
    }
}

/// Decides whether a run hit its configured memory or process cgroup limit from how the process exited and
/// the event counts read before cgroup teardown.
#[must_use]
pub fn run_limit_hit(
    exit: crate::decide::outcome::ExitStatus,
    events: Option<RunCgroupEvents>,
    limits: RunLimits,
) -> Option<RunLimitHit> {
    let events = events?;
    if exit == crate::decide::outcome::ExitStatus::Signal
        && limits.memory_max_mib > 0
        && events.oom_kill.is_some_and(|count| count > 0)
    {
        return Some(RunLimitHit::Memory {
            limit_mib: limits.memory_max_mib,
        });
    }
    if limits.tasks_max > 0 && events.pids_max.is_some_and(|count| count > 0) {
        return Some(RunLimitHit::Processes {
            limit_tasks: limits.tasks_max,
        });
    }
    None
}
