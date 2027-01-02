//! The facts of the host for `agent hostctl host`: load, CPU, memory, disk and the services.
//!
//! It reuses the readers of `crate::debug::machine` (kept `pub(crate)`; the statvfs provider and its
//! system default are re-exported here), from an injectable procfs root, an injectable
//! statvfs provider and an injectable sample window, so that tests read a fake procfs and never the
//! real machine's numbers. A section that cannot be read comes back as the reason for its
//! `not readable` line; the other sections are still given.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_core::hostctl::{CpuFacts, DiskFacts, LoadFacts, MemoryFacts, TopProcesses};

/// The statvfs provider and its system default: `debug::machine` keeps the items `pub(crate)`, this
/// module is the one public way in for the callers that gather facts (`agent`'s service) and their
/// tests.
pub use crate::debug::machine::{StatvfsProvider, StatvfsStats, default_statvfs};
use crate::process::error_chain;

/// A GiB in bytes, for the GiB the report shows.
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The most bytes of an `str` field of a procfs file that a reader reads.
const PROCFS_READ_LIMIT: u64 = 1024 * 1024;

/// The CPU split and the process rankings of one sample window.
#[cfg_attr(not(test), expect(dead_code, reason = "wired in the GREEN commit of this fix pass"))]
pub(crate) struct SampleFacts {
    /// The CPU split over the window, or its reason.
    pub(crate) cpu: Result<CpuFacts, String>,
    /// The process rankings over the window, or their reason.
    pub(crate) top: Result<TopProcesses, String>,
}

#[cfg_attr(not(test), expect(dead_code, reason = "wired in the GREEN commit of this fix pass"))]
pub(crate) async fn sample_window(
    procfs: &Path,
    ticks_per_second: Option<std::num::NonZeroU64>,
    own_uid: u32,
    window: Duration,
    wait: impl FnOnce(Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) -> SampleFacts {
    // The branch bodies wait for the GREEN commit; the stub only fails the tests on their reasons.
    wait(window).await;
    let known = procfs.is_empty() || ticks_per_second.is_none();
    std::hint::black_box((own_uid, known));
    SampleFacts {
        cpu: Err("stump".to_owned()),
        top: Err("stump".to_owned()),
    }
}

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

/// The most processes a top section lists.
const TOP_LINES: usize = 5;

/// How many bytes are one MB for the write rates: a decimal megabyte.
const BYTES_PER_MB: f64 = 1_000_000.0;

/// How long a task id is: `task-`, 8 digits, `-`, 6 digits, `-`, 4 lowercase-alphanumeric marks.
const TASK_ID_LEN: usize = 25;

/// The first `task-\d{8}-\d{6}-[a-z0-9]{4}` id in `text`, if there is one; the caller keeps nothing
/// else of the text the id came from.
fn task_id_in(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for (start, window) in bytes.windows(TASK_ID_LEN).enumerate() {
        if !text.is_char_boundary(start) {
            continue;
        }
        // `windows` hands out slices of the length `TASK_ID_LEN`, so the `get`s below only answer
        // `None` when a length is entered wrong; the window is never indexed unchecked.
        let digits = |from: usize, len: usize| -> bool {
            window
                .get(from..from + len)
                .is_some_and(|marks| marks.iter().all(u8::is_ascii_digit))
        };
        let head = window.get(..5).is_some_and(|marks| marks == b"task-");
        let dash = |at: usize| window.get(at).is_some_and(|mark| *mark == b'-');
        let local = window.get(21..TASK_ID_LEN).is_some_and(|marks| {
            marks
                .iter()
                .all(|mark| mark.is_ascii_lowercase() || mark.is_ascii_digit())
        });
        if head && digits(5, 8) && dash(13) && digits(14, 6) && dash(20) && local {
            // The head, the digits and the local marks are all ASCII, so `from_utf8` cannot fail.
            return std::str::from_utf8(window).ok().map(str::to_owned);
        }
    }
    None
}
/// One complete reading of a process's cpu and io files over a sample window.
struct ProcessReading {
    /// `utime + stime`, in clock ticks.
    work_ticks: u64,
    /// Bytes the process wrote, from the `write_bytes` line of `/proc/<pid>/io`.
    write_bytes: u64,
    /// The program name, from `/proc/<pid>/comm`, trimmed.
    comm: String,
    /// The task id named by the command line, else by the working directory.
    task: Option<String>,
}

/// Reads one process's procfs files. `None` when any of the stat, io or comm files cannot be read:
/// the caller skips such a process and counts it, which the process line of the answer names. An
/// unreadable command line or working directory is not that: only the task id is lost.
async fn read_process(procfs: &Path, pid: u32) -> Option<ProcessReading> {
    let dir = procfs.join(pid.to_string());
    let stat = crate::debug::machine::read_proc_string_bounded(&dir.join("stat"), PROCFS_READ_LIMIT)
        .await
        .ok()?;
    // The first two fields are `<pid> (<comm>)`, and a comm itself may hold parens and spaces: the
    // numbered fields begin after the first `) `. State and the counters are before utime, so utime
    // sits at the 11th place and stime at the 12th, both after the single state field.
    let fields = stat.split_once(") ")?.1.split_whitespace().collect::<Vec<&str>>();
    let utime = fields.get(11).and_then(|field| field.parse::<u64>().ok())?;
    let stime = fields.get(12).and_then(|field| field.parse::<u64>().ok())?;
    let io = crate::debug::machine::read_proc_string_bounded(&dir.join("io"), PROCFS_READ_LIMIT)
        .await
        .ok()?;
    let write_bytes = io
        .lines()
        .find_map(|line| line.strip_prefix("write_bytes "))
        .and_then(|rest| rest.trim().parse::<u64>().ok())?;
    let comm = crate::debug::machine::read_proc_string_bounded(&dir.join("comm"), PROCFS_READ_LIMIT)
        .await
        .ok()?;
    // A comm is at most 15 characters in the kernel; the report's cut bound catches anything longer.
    let comm_text = comm.trim().chars().take(15).collect();
    Some(ProcessReading {
        work_ticks: utime.saturating_add(stime),
        write_bytes,
        comm: comm_text,
        task: task_of(&dir).await,
    })
}

/// The task id of a process: the first one in its command line, else the first one in the target of
/// its working directory; without a task when neither names one. An unreadable command line falls
/// back to the working directory, which is the contracted order of the two sources.
async fn task_of(dir: &Path) -> Option<String> {
    let from_command_line = crate::debug::machine::read_proc_string_bounded(&dir.join("cmdline"), PROCFS_READ_LIMIT)
        .await
        .ok()
        .and_then(|cmdline| task_id_in(&cmdline));
    if let Some(task) = from_command_line {
        return Some(task);
    }
    // The cwd's target only counts after the command line did: the contracted order of the two.
    let cwd = tokio::fs::read_link(dir.join("cwd")).await.ok()?;
    task_id_in(&cwd.to_string_lossy())
}

/// Every process directory of `procfs`, each with its complete reading or the mark that it could not
/// be read. The pid order the map keeps is the one ties are resolved by.
async fn snapshot(procfs: &Path) -> Result<std::collections::BTreeMap<u32, Option<ProcessReading>>, String> {
    let mut processes = std::collections::BTreeMap::new();
    let entries = std::fs::read_dir(procfs)
        .map_err(|source| format!("cannot read the process list of {}: {}", procfs.display(), source))?;
    for entry in entries {
        let entry =
            entry.map_err(|source| format!("a process entry of {} cannot be read: {}", procfs.display(), source))?;
        let name = entry.file_name().into_string();
        let Ok(name) = name else { continue }; // not a pid, no part of the answer
        let Ok(pid) = name.parse::<u32>() else { continue };
        processes.insert(pid, read_process(procfs, pid).await);
    }
    Ok(processes)
}

/// The process sampling of the same sample window the cpu split is taken in: two scans of `procfs`
/// a `window` apart, their difference per process, the top five by cpu ticks and by bytes written
/// (ties by pid) and how many processes were skipped because theirs could not be read. A process that
/// appears or ends inside the window carries no comparable pair and is left out without an error.
#[expect(
    clippy::cast_precision_loss,
    reason = "the tick and byte counters are bounded procfs numbers, like the GiB casts of this module; no window of a report holds a value that loses a fraction that matters"
)]
pub(crate) async fn top_processes(
    procfs: &Path,
    ticks_per_second: std::num::NonZeroU64,
    window: std::time::Duration,
    wait: impl FnOnce(std::time::Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) -> Result<agent_core::hostctl::TopProcesses, String> {
    // The percentages attribute ticks to whole seconds of the window; a shorter window says nothing.
    if window.as_secs_f64() <= 0.0 {
        return Err("the sample window lasts no second".to_owned());
    }
    let first = snapshot(procfs).await?;
    wait(window).await;
    let second = snapshot(procfs).await?;

    let mut ticks: Vec<(u32, u64)> = Vec::new();
    let mut written: Vec<(u32, u64)> = Vec::new();
    let mut unreadable = 0u32;
    for (pid, now) in &second {
        let Some(before) = first.get(pid) else {
            // Not in the first scan at all: it appeared inside the window, so it is left out.
            continue;
        };
        match before.as_ref().zip(now.as_ref()) {
            Some((before, after)) => {
                // A counter that went backwards carries no comparable pair: the reading is skipped.
                if let (Some(work), Some(bytes)) = (
                    after.work_ticks.checked_sub(before.work_ticks),
                    after.write_bytes.checked_sub(before.write_bytes),
                ) {
                    // A process that wrote nothing in the window is no writer; one that used no cpu
                    // time is no user: a zero section would only ever be a full list of zeros in
                    // order.
                    if bytes > 0 {
                        written.push((*pid, bytes));
                    }
                    if work > 0 {
                        ticks.push((*pid, work));
                    }
                } else {
                    unreadable = unreadable.saturating_add(1);
                }
            }
            // In the first scan's directory but partly unreadable, now or before: skipped and counted.
            None => unreadable = unreadable.saturating_add(1),
        }
    }
    // Largest first, ties by the ascending pid; at most [`TOP_LINES`] lines each.
    ticks.sort_unstable_by(|(pid_a, step_a), (pid_b, step_b)| step_b.cmp(step_a).then(pid_a.cmp(pid_b)));
    written.sort_unstable_by(|(pid_a, step_a), (pid_b, step_b)| step_b.cmp(step_a).then(pid_a.cmp(pid_b)));
    ticks.truncate(TOP_LINES);
    written.truncate(TOP_LINES);

    let seconds = window.as_secs_f64();
    let per_second = ticks_per_second.get() as f64;
    let lines_cpu = ticks
        .iter()
        .filter_map(|(pid, work)| {
            let ProcessReading {
                work_ticks: _,
                write_bytes: _,
                comm,
                task,
            } = second.get(pid)?.as_ref()?;
            Some(agent_core::hostctl::TopCpuProcess {
                comm: comm.clone(),
                // Per cent of one processor over the window, like `top` (a process may hold more).
                cpu_percent: *work as f64 / (per_second * seconds) * 100.0,
                task: task.clone(),
            })
        })
        .collect();
    let lines_writes = written
        .iter()
        .filter_map(|(pid, bytes)| {
            let ProcessReading {
                work_ticks: _,
                write_bytes: _,
                comm,
                task,
            } = second.get(pid)?.as_ref()?;
            Some(agent_core::hostctl::TopDiskProcess {
                comm: comm.clone(),
                mb_written: (*bytes as f64 / seconds) / BYTES_PER_MB,
                task: task.clone(),
            })
        })
        .collect();
    Ok(agent_core::hostctl::TopProcesses {
        cpu: lines_cpu,
        disk: lines_writes,
        unreadable,
    })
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
    // The top percentages count their ticks by the same ticks-per-second the other cpu numbers use;
    // the two scans run in the same window as the cpu split's two reads.
    let top = match crate::debug::machine::clock_ticks_per_second().await {
        Ok(per_second) => {
            top_processes(procfs, per_second, window, |_| {
                Box::pin(async move { tokio::time::sleep(window).await })
            })
            .await
        }
        Err(error) => Err(format!("clock ticks per second unavailable: {}", error_chain(&error))),
    };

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
        top,
    }
}

#[cfg(test)]
mod tests;
