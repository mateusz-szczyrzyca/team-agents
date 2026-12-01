//! The page `/instances`: this host's name, uptime, load, CPU use, memory and swap, its real file systems and the
//! size of `AGENTS_HOME`. The page is built from a list of hosts that holds one entry today, so that more hosts can
//! come later. Read-only: the readings come from `/proc` and `statvfs`, and nothing is written.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::html::{Html, Markup};
use crate::worktrees::Outcome;

/// How far apart two readings of `/proc/stat` must be before the later one replaces the earlier as the end of the
/// CPU interval.
pub(crate) const CPU_INTERVAL: Duration = Duration::from_secs(1);

/// Why a text of `/proc` cannot be read as the reading it should hold.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ParseError {
    /// A line or a field the reading needs is not in the text.
    #[error("the reading has no {field}")]
    Missing {
        /// What is missing, as the kernel names it.
        field: &'static str,
    },
    /// A field is not a whole number.
    #[error("the field {field} is not a whole number")]
    Number {
        /// The field that is not a number.
        field: &'static str,
        /// The parser's reason.
        #[source]
        source: std::num::ParseIntError,
    },
    /// A field is not a decimal number.
    #[error("the field {field} is not a decimal number")]
    Decimal {
        /// The field that is not a number.
        field: &'static str,
        /// The parser's reason.
        #[source]
        source: std::num::ParseFloatError,
    },
}

/// The CPU time counters of `/proc/stat`, in the kernel's ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CpuTimes {
    /// Every tick of every state the machine counted.
    pub(crate) total: u64,
    /// The ticks spent idle or waiting for input and output.
    pub(crate) idle: u64,
}

/// A share of the CPU in tenths of a percent: 500 is 50.0 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tenths(pub(crate) u16);

/// Memory and swap of `/proc/meminfo`, in kibibytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Memory {
    /// All memory the machine has.
    pub(crate) total: u64,
    /// The memory a program can still get without swapping.
    pub(crate) available: u64,
    /// All swap space.
    pub(crate) swap_total: u64,
    /// The swap space not in use.
    pub(crate) swap_free: u64,
}

/// The load averages of `/proc/loadavg`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Load {
    /// Over the last minute.
    pub(crate) one: f64,
    /// Over the last five minutes.
    pub(crate) five: f64,
    /// Over the last fifteen minutes.
    pub(crate) fifteen: f64,
}

/// A mounted file system of `/proc/self/mounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
    /// The device or remote share the file system is on.
    pub(crate) source: String,
    /// Where it is mounted.
    pub(crate) point: PathBuf,
    /// The kind of file system, as the kernel names it.
    pub(crate) fs_type: String,
}

/// What `statvfs` says about a mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Usage {
    /// The sizes in bytes.
    Known {
        /// The size of the file system.
        total: u64,
        /// The space a user can still use.
        free: u64,
    },
    /// `statvfs` failed for the mount; the page says so.
    Unreadable,
}

/// A real file system with its usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Disk {
    /// The mount.
    pub(crate) mount: Mount,
    /// Its size and free space.
    pub(crate) usage: Usage,
}

/// One host of the page.
#[derive(Debug, Clone)]
pub(crate) struct Host {
    /// The name the host gives itself.
    pub(crate) name: String,
    /// The time since boot.
    pub(crate) uptime: Duration,
    /// The load averages.
    pub(crate) load: Load,
    /// The CPU use over the last interval; `None` until two readings exist.
    pub(crate) cpu: Option<Tenths>,
    /// Memory and swap.
    pub(crate) memory: Memory,
    /// The real file systems.
    pub(crate) disks: Vec<Disk>,
    /// The cached size of `AGENTS_HOME`; `None` until the first measurement finishes.
    pub(crate) home: Option<Outcome>,
}

/// Reads the counters of the line `cpu` of `/proc/stat`.
pub(crate) fn parse_cpu_stat(_text: &str) -> Result<CpuTimes, ParseError> {
    Ok(CpuTimes { total: 0, idle: 0 })
}

/// The CPU use between two readings; `None` when no tick passed or a counter went back.
pub(crate) fn cpu_use(_before: CpuTimes, _after: CpuTimes) -> Option<Tenths> {
    Some(Tenths(0))
}

/// Reads memory and swap from `/proc/meminfo`.
pub(crate) fn parse_meminfo(_text: &str) -> Result<Memory, ParseError> {
    Err(ParseError::Missing { field: "MemTotal" })
}

/// Reads `/proc/loadavg`.
pub(crate) fn parse_loadavg(_text: &str) -> Result<Load, ParseError> {
    Err(ParseError::Missing { field: "load" })
}

/// Reads `/proc/uptime`, whole seconds.
pub(crate) fn parse_uptime(_text: &str) -> Result<Duration, ParseError> {
    Err(ParseError::Missing { field: "uptime" })
}

/// The real file systems of `/proc/self/mounts`: virtual kinds and a second mount of a device are left out.
pub(crate) fn parse_mounts(_text: &str) -> Vec<Mount> {
    Vec::new()
}

/// The CPU readings the page keeps between two requests.
#[derive(Debug, Default)]
pub(crate) struct CpuSampler {
    /// The readings; the lock guards only them.
    readings: Mutex<Readings>,
}

/// The two readings that bound the CPU interval.
#[derive(Debug, Default)]
struct Readings {
    /// The start of the interval.
    previous: Option<(Instant, CpuTimes)>,
    /// The end of the interval.
    latest: Option<(Instant, CpuTimes)>,
}

impl CpuSampler {
    /// Records a reading taken at `now` and answers the CPU use of the interval it ends; `None` while only one
    /// reading exists.
    pub(crate) fn observe(&self, _now: Instant, _times: CpuTimes) -> Option<Tenths> {
        let _ = &self.readings;
        None
    }
}

/// The HTML of the page: one section for each host.
pub(crate) fn markup(_hosts: &[Host]) -> Markup {
    Html::new().finish()
}

#[cfg(test)]
mod tests;
