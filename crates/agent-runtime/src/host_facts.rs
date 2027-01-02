//! The facts of the host for `agent hostctl host`: load, CPU, memory, disk and the services.
//!
//! It reuses the readers of `crate::debug::machine` (kept `pub(crate)`; the statvfs provider and its
//! system default are re-exported here), from an injectable procfs root, an injectable
//! statvfs provider and an injectable sample window, so that tests read a fake procfs and never the
//! real machine's numbers. A section that cannot be read comes back as the reason for its
//! `not readable` line; the other sections are still given.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::hostctl::{CpuFacts, DiskFacts, LoadFacts, MemoryFacts};

/// The statvfs provider and its system default: `debug::machine` keeps the items `pub(crate)`, this
/// module is the one public way in for the callers that gather facts (`agent`'s service) and their
/// tests.
pub use crate::debug::machine::{StatvfsProvider, StatvfsStats, default_statvfs};
use crate::process::error_chain;

/// A GiB in bytes, for the GiB the report shows.
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The most bytes of an `str` field of a procfs file that a reader reads.
const PROCFS_READ_LIMIT: u64 = 1024 * 1024;

/// The most seconds `systemctl show` may take before its unit line is a failure.
const SYSTEMCTL_SHOW_SECONDS: u64 = 10;

/// The load averages of the host, from `loadavg`, and its CPU count.
///
/// # Errors
/// When `loadavg` cannot be read or parsed: the reason is one line for the report.
pub(crate) async fn load_facts(procfs: &Path) -> Result<LoadFacts, String> {
    let (one, five, fifteen) = crate::debug::machine::read_loadavg(procfs).await.map_err(|error| {
        format!(
            "cannot read {}: {}",
            procfs.join("loadavg").display(),
            error_chain(&error)
        )
    })?;
    let cpus = std::thread::available_parallelism()
        .map_err(|error| format!("cannot count the CPUs: {}", error_chain(&error)))?;
    let cpus = u32::try_from(cpus.get()).map_err(|_conversion| "the CPU count does not fit into u32".to_owned())?;
    Ok(LoadFacts {
        one,
        five,
        fifteen,
        cpus,
    })
}

/// The memory and swap of the host in GiB, from `meminfo`; without swap in `meminfo`, both swap
/// values are 0.
///
/// # Errors
/// When `meminfo` cannot be read, lacks a needed field or has a value that is not a count.
pub(crate) async fn memory_facts(procfs: &Path) -> Result<MemoryFacts, String> {
    let bytes = crate::debug::machine::read_meminfo(procfs).await.map_err(|error| {
        format!(
            "cannot read {}: {}",
            procfs.join("meminfo").display(),
            error_chain(&error)
        )
    })?;
    let total_gib = bytes.total_bytes;
    let available_gib = bytes.available_bytes;
    let Some(total_bytes) = total_gib else {
        return Err("MemTotal is not in meminfo".to_owned());
    };
    let Some(available_bytes) = available_gib else {
        return Err("MemAvailable is not in meminfo".to_owned());
    };
    let used_bytes = total_bytes.checked_sub(available_bytes);
    let Some(used_bytes) = used_bytes else {
        return Err(format!(
            "MemAvailable {available_bytes} is above MemTotal {total_bytes} in meminfo"
        ));
    };
    let (swap_used_bytes, swap_total_bytes) = match (bytes.swap_total, bytes.swap_free) {
        (Some(total), Some(free)) if free <= total => (total - free, total),
        (Some(_), Some(_)) => return Err("SwapFree is above SwapTotal in meminfo".to_owned()),
        (Some(_), None) => return Err("SwapFree is not in meminfo".to_owned()),
        (None, Some(_)) => return Err("SwapTotal is not in meminfo".to_owned()),
        (None, None) => (0, 0),
    };
    Ok(MemoryFacts {
        used_gib: bytes_in_gib(used_bytes),
        total_gib: bytes_in_gib(total_bytes),
        available_gib: bytes_in_gib(available_bytes),
        swap_used_gib: bytes_in_gib(swap_used_bytes),
        swap_total_gib: bytes_in_gib(swap_total_bytes),
    })
}

/// The filesystem that holds the agent home, from the statvfs provider: free and total in GiB, and
/// how much of it is in use.
///
/// # Errors
/// When the provider fails, or the filesystem's block size is 0 (no GiB can be computed).
pub(crate) async fn disk_facts(home: &Path, provider: Arc<dyn StatvfsProvider>) -> Result<DiskFacts, String> {
    let task = crate::debug::machine::query_statvfs(provider, home.to_path_buf());
    let bytes = task.await.map_err(|error| {
        // The reply names no path under a home directory, so the section's reason does not either:
        // the full detail (the path and the report of the system call) stays in the log.
        tracing::debug!(
            home = %home.display(),
            reason = %error_chain(&error),
            "the statvfs of the filesystem of AGENTS_HOME failed"
        );
        "cannot statvfs the filesystem of AGENTS_HOME: the system call failed".to_owned()
    })?;
    let fragment = bytes.fragment_size;
    if fragment == 0 {
        return Err("statvfs of the filesystem of AGENTS_HOME has a block size of 0".to_owned());
    }
    let used_bytes = bytes
        .total_blocks
        .saturating_sub(bytes.available_blocks)
        .checked_mul(fragment);
    let free_bytes = bytes.available_blocks.checked_mul(fragment);
    let size_bytes = bytes.total_blocks.checked_mul(fragment);
    let (Some(used), Some(free), Some(size)) = (used_bytes, free_bytes, size_bytes) else {
        tracing::debug!(
            home = %home.display(),
            blocks = bytes.total_blocks,
            fragment,
            "the byte counts of the filesystem of AGENTS_HOME do not fit u64"
        );
        return Err("the byte counts of the filesystem of AGENTS_HOME do not fit u64".to_owned());
    };
    if size == 0 {
        return Err("statvfs of the filesystem of AGENTS_HOME reports no blocks".to_owned());
    }
    Ok(DiskFacts {
        free_gib: bytes_in_gib(free),
        size_gib: bytes_in_gib(size),
        used_percent: share(used, size),
    })
}

/// The CPU split of the host over one sample window, from two reads of `stat` a window apart: work
/// and stolen time against idle and disk waits, in per cent of the window, and the processes blocked
/// on disk at the end of the window.
///
/// `wait` is what the reader does between the two reads; in production it sleeps the window, a test
/// rewrites its fake's `stat` there.
///
/// # Errors
/// When `stat` cannot be read twice, or a number of it is not an unsigned count.
pub(crate) async fn cpu_split(
    procfs: &Path,
    window: Duration,
    wait: impl FnOnce(Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) -> Result<CpuFacts, String> {
    let stat = procfs.join("stat");
    let first = read_stat(&stat).await?;
    wait(window).await;
    let second = read_stat(&stat).await?;
    let busy = second
        .work
        .checked_sub(first.work)
        .ok_or("the second read of stat has less work than the first")?;
    let idle = second
        .idle
        .checked_sub(first.idle)
        .ok_or("the second read of stat has less idle than the first")?;
    let wait_ticks = second
        .iowait
        .checked_sub(first.iowait)
        .ok_or("the second read of stat has less iowait than the first")?;
    let total = busy
        .checked_add(idle)
        .and_then(|sum| sum.checked_add(wait_ticks))
        .ok_or("the cpu ticks of stat do not fit u64")?;
    if total == 0 {
        return Err("the two reads of stat differ by no tick".to_owned());
    }
    Ok(CpuFacts {
        busy_percent: share(busy, total),
        idle_percent: share(idle, total),
        wait_percent: share(wait_ticks, total),
        blocked: second.blocked,
        sample_seconds: u32::try_from(window.as_secs())
            .map_err(|_conversion| "the sample window does not fit u32 seconds".to_owned())?,
    })
}

/// The counts of one read of `/proc/stat`: the ticks that work, idle and wait on disk were given.
struct StatCounts {
    /// `user+nice+system+irq+softirq+steal`: ticks that did not rest.
    work: u64,
    /// Ticks at rest.
    idle: u64,
    /// Ticks waiting on disk.
    iowait: u64,
    /// Processes blocked on disk.
    blocked: u32,
}

/// Reads `/proc/stat`'s cpu line and its `procs_blocked`.
///
/// # Errors
/// When the file cannot be read, its numbers are not unsigned ticks, or the needed fields are not there.
async fn read_stat(path: &Path) -> Result<StatCounts, String> {
    let text = crate::debug::machine::read_proc_string_bounded(path, PROCFS_READ_LIMIT)
        .await
        .map_err(|error| format!("cannot read {}: {}", path.display(), error_chain(&error)))?;
    let mut work = None;
    let mut idle = None;
    let mut iowait = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("cpu  ") {
            let numbers = rest
                .split_whitespace()
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|source| format!("a cpu tick of {} is not a count: {}", path.display(), source))?;
            if numbers.len() < 7 {
                return Err(format!("{} names less than 7 cpu ticks", path.display()));
            }
            // user, nice, system are work; 3 is idle, 4 waits on disk; irq, softirq and steal are
            // work again. `steal` is the 8th field: 0 when an older kernel names fewer fields.
            let Some(seven) = numbers.get(..7) else {
                // The length check above keeps this out; the pattern is here for the compiler.
                return Err(format!("{} names less than 7 cpu ticks", path.display()));
            };
            let &[user, nice, system, at_rest, waiting, irq, softirq] = seven else {
                // The slice above is exactly seven numbers long; the pattern is here for the compiler.
                return Err(format!("{} names less than 7 cpu ticks", path.display()));
            };
            let steal = numbers.get(7).copied().unwrap_or(0);
            let ticks = [user, nice, system, irq, softirq, steal];
            work = Some(ticks.into_iter().sum());
            idle = Some(at_rest);
            iowait = Some(waiting);
        }
        if let Some(rest) = line.strip_prefix("procs_blocked ") {
            let blocked = rest
                .trim()
                .parse::<u32>()
                .map_err(|source| format!("procs_blocked of {} is not a count: {}", path.display(), source))?;
            return Ok(StatCounts {
                work: work.ok_or_else(|| format!("{} has no cpu line before procs_blocked", path.display()))?,
                idle: idle.ok_or_else(|| format!("{} has no cpu line before procs_blocked", path.display()))?,
                iowait: iowait.ok_or_else(|| format!("{} has no cpu line before procs_blocked", path.display()))?,
                blocked,
            });
        }
    }
    Err(format!("{} has no cpu line", path.display()))
}

/// A unit's line for the services section: `<unit> <state> since <time>`, from
/// `systemctl --user show <unit> --property=ActiveState,ActiveEnterTimestamp`; a unit that cannot be
/// read comes back as `<unit> unknown since - (reason)`.
///
/// # Errors
/// Never fails for its caller: an unreadable unit is a line of its own.
pub(crate) async fn unit_lines(units: &[String]) -> Vec<String> {
    let mut lines = Vec::with_capacity(units.len());
    for unit in units {
        lines.push(unit_line(unit).await);
    }
    lines
}

/// Whether every line of `lines` is a unit line that could not be read. With no unit configured the
/// services section is empty, and the caller decides from its configured units how to count that; an
/// empty `lines` here names no unread unit.
///
/// The service uses this to count the services section for its `Failed` outcome: a services section of
/// only unreadable units counts as unreadable.
#[must_use]
pub fn all_unit_lines_unknown(lines: &[String]) -> bool {
    !lines.is_empty() && lines.iter().all(|line| line.contains(" unknown since - ("))
}

/// One unit's line, from `systemctl --user show` with its fixed arguments.
async fn unit_line(unit: &str) -> String {
    let mut command = tokio::process::Command::new("systemctl");
    command
        .arg("--user")
        .arg("show")
        .arg(unit)
        .arg("--property=ActiveState,ActiveEnterTimestamp")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(Duration::from_secs(SYSTEMCTL_SHOW_SECONDS), command.output()).await {
        Ok(result) => match result {
            Ok(output) => output,
            Err(source) => return unknown_line(unit, &format!("cannot run systemctl show: {source}")),
        },
        Err(_elapsed) => {
            return unknown_line(
                unit,
                &format!("systemctl show of {unit} took more than {SYSTEMCTL_SHOW_SECONDS} seconds"),
            );
        }
    };
    if output.status.success() {
        match into_lines(unit, &String::from_utf8_lossy(&output.stdout)) {
            Ok(line) => line,
            Err(reason) => unknown_line(unit, &reason),
        }
    } else {
        // The program's own output stays out of the reply: it may name paths the report shows no one.
        // The stderr is logged instead; bytes that are not text show as replacement characters there.
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::debug!(
            unit,
            stderr = %stderr.trim(),
            "systemctl show of {unit} failed"
        );
        unknown_line(unit, &format!("systemctl show of {unit} failed"))
    }
}

/// `systemctl show`'s output into the unit's line.
///
/// # Errors
/// When the output names no state and no timestamp, or its `PropertiesEnd` is not last.
fn into_lines(unit: &str, stdout: &str) -> Result<String, String> {
    let mut state = None;
    let mut since = None;
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("ActiveState=") {
            state = Some(rest.trim().to_owned());
        }
        if let Some(rest) = line.strip_prefix("ActiveEnterTimestamp=") {
            since = Some(rest.trim().to_owned());
        }
        if line == "PropertiesEnd" {
            break;
        }
    }
    let (Some(state), Some(since)) = (state, since) else {
        return Err(String::from(
            "systemctl show named no ActiveState and no ActiveEnterTimestamp",
        ));
    };
    // A unit that was never active has no `ActiveEnterTimestamp`: the line shows the dash, not a bare end.
    let since = if since.is_empty() { "-" } else { since.as_str() };
    Ok(format!("{unit} {state} since {since}"))
}

/// The line of a unit whose service facts could not be read.
fn unknown_line(unit: &str, reason: &str) -> String {
    format!("{unit} unknown since - ({})", reason.lines().next().unwrap_or(""))
}

/// A byte count as GiB: bytes above 2^53 come back rounded, but such a count no filesystem reports.
fn bytes_in_gib(bytes: u64) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "no filesystem reports so many bytes that rounding at 2^53 matters"
    )]
    let value = bytes as f64;
    value / GIB
}

/// `part` of `total` in per cent, one tick of precision in the floats only.
fn share(part: u64, total: u64) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "tick counts never pass 2^53")]
    let part = part as f64;
    #[expect(clippy::cast_precision_loss, reason = "tick counts never pass 2^53")]
    let total = total as f64;
    part / total * 100.0
}

/// The most bytes of the machine's test lock file that the reader reads.
const TEST_LOCK_READ_LIMIT: u64 = 4 * 1024;

/// How long a measurement of the `sizes` section is kept before it is measured again.
pub const SIZES_REMEASURE: Duration = Duration::from_mins(10);

/// The running image tag and the commit of `origin/main`, from `podman image inspect` and
/// `git ls-remote`, both with fixed arguments from `hostctl.toml` and a ten-second bound.
///
/// A half that cannot be read is its reason in the struct; the other half still comes back.
pub async fn live_facts(image: &str, origin: Option<&str>) -> agent_core::hostctl::LiveFacts {
    // RED stub: the two programs are not run yet.
    let _ = image;
    agent_core::hostctl::LiveFacts {
        running: Ok(String::new()),
        origin: origin.map(|_| Ok(String::new())),
    }
}

/// The holder of the machine's test lock, from the lock file at `path`: its label, the task id its
/// `dir=` line names and the age of the file. No path of the lock file or of the holder's directory
/// comes back.
pub async fn test_lock_facts(path: &Path) -> agent_core::hostctl::TestLockFacts {
    // RED stub: the lock file is never read.
    let _ = path;
    agent_core::hostctl::TestLockFacts { holder: None }
}

/// The service's memory of the last `sizes` measurement: the walk runs at most once every
/// [`SIZES_REMEASURE`], and the report prints the age of the measurement it shows.
#[derive(Debug, Default)]
pub struct SizesCache {
    /// The last measurement and its moment, when one was taken.
    last: std::sync::Mutex<Option<(Instant, agent_core::hostctl::SizesFacts)>>,
}

impl SizesCache {
    /// A cache with no measurement yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The sizes of `home` at `now`: the last measurement when it is younger than [`SIZES_REMEASURE`],
    /// otherwise a fresh walk.
    pub async fn sizes(
        &self,
        now: Instant,
        home: &Path,
    ) -> Result<agent_core::hostctl::SizesFacts, String> {
        // RED stub: nothing is measured.
        let _ = (now, home);
        Ok(agent_core::hostctl::SizesFacts {
            verify: agent_core::hostctl::SizeFacts {
                gib: 0.0,
                complete: true,
            },
            history: agent_core::hostctl::SizeFacts {
                gib: 0.0,
                complete: true,
            },
            measured_minutes: 0,
        })
    }
}

/// Gathers every section of the host report in one struct: the readers run one after another.
///
/// The CPU split is taken live: two reads of `/proc/stat` a `window` apart. A section that cannot be
/// read is its reason in the struct; the report names it and keeps the others.
pub async fn gather(
    procfs: &Path,
    home: &Path,
    provider: Arc<dyn StatvfsProvider>,
    window: Duration,
    units: &[String],
) -> agent_core::hostctl::HostFacts {
    agent_core::hostctl::HostFacts {
        load: load_facts(procfs).await,
        cpu: cpu_split(procfs, window, |window| {
            Box::pin(async move { tokio::time::sleep(window).await })
        })
        .await,
        memory: memory_facts(procfs).await,
        disk: disk_facts(home, provider).await,
        // The service's own line is appended by the caller, which knows its version and its start.
        services: Ok(unit_lines(units).await),
    }
}

#[cfg(test)]
mod tests;
