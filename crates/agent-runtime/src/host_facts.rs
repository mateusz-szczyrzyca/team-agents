//! The facts of the host for `agent hostctl host`: load, CPU, memory, disk, the processes with the
//! most CPU and disk writes, the services, the running image against `origin/main`, the machine's
//! test lock and the sizes of the build directory and the history.
//!
//! It reuses the readers of `crate::debug::machine` (kept `pub(crate)`; the statvfs provider and its
//! system default are re-exported here), from an injectable procfs root, an injectable
//! statvfs provider and an injectable sample window, so that tests read a fake procfs and never the
//! real machine's numbers. A section that cannot be read comes back as the reason for its
//! `not readable` line; the other sections are still given.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use agent_core::hostctl::{
    CpuFacts, DiskFacts, LiveFacts, LoadFacts, MemoryFacts, SizeFacts, SizesFacts, TestLockFacts, TestLockHolder,
    TopProcesses,
};

/// The statvfs provider and its system default: `debug::machine` keeps the items `pub(crate)`, this
/// module is the one public way in for the callers that gather facts (`agent`'s service) and their
/// tests.
pub use crate::debug::machine::{StatvfsProvider, StatvfsStats, default_statvfs};
use crate::process::{CaptureError, CaptureLimits, capture, error_chain};

/// A GiB in bytes, for the GiB the report shows.
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The most bytes of an `str` field of a procfs file that a reader reads.
const PROCFS_READ_LIMIT: u64 = 1024 * 1024;

/// The CPU split and the process rankings of one sample window.
pub(crate) struct SampleFacts {
    /// The CPU split over the window, or its reason.
    pub(crate) cpu: Result<CpuFacts, String>,
    /// The process rankings over the window, or their reason.
    pub(crate) top: Result<TopProcesses, String>,
}

/// The CPU split and the process rankings of one shared sample window: both first readings the
/// window takes before the one `wait`, both second readings after it, so the two sections cover the
/// same seconds. In production the `wait` sleeps `window`; a test rewrites its fake in it.
///
/// # Errors
/// `cpu` carries the reason when `stat` cannot be read twice, `top` the reason when the process list
/// or the rankings cannot be taken; each is reported one per section.
pub(crate) async fn sample_window(
    procfs: &Path,
    ticks_per_second: Option<std::num::NonZeroU64>,
    own_uid: u32,
    window: Duration,
    wait: impl FnOnce(Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) -> SampleFacts {
    let stat = procfs.join("stat");
    let first_processes = snapshot(procfs, own_uid).await;
    let first = read_stat(&stat).await;
    wait(window).await;
    let second_processes = snapshot(procfs, own_uid).await;
    let second = read_stat(&stat).await;
    let cpu = match (first, second) {
        (Ok(first), Ok(second)) => cpu_facts(&first, &second, window),
        (Err(reason), _) | (_, Err(reason)) => Err(reason),
    };
    let top = match (ticks_per_second, first_processes, second_processes) {
        (Some(ticks), Ok(first), Ok(second)) => top_facts(ticks, &first, &second, window),
        (None, _, _) => Err("clock ticks per second unavailable".to_owned()),
        (_, Err(reason), _) | (_, _, Err(reason)) => Err(reason),
    };
    SampleFacts { cpu, top }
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

/// The CPU split of the host from two reads of `stat` a window apart, already taken: work and
/// stolen time against idle and disk waits, in per cent of the window, and the processes blocked on
/// disk at the end of the window.
///
/// # Errors
/// When a counter went backwards, the ticks do not fit `u64`, or the two reads differ by no tick.
fn cpu_facts(first: &StatCounts, second: &StatCounts, window: Duration) -> Result<CpuFacts, String> {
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

/// The first `task-\d{8}-\d{6}-[a-z0-9]{4}` id in `bytes`, if there is one; the caller keeps nothing
/// else of the bytes the id came from. The scan runs over the raw bytes, so a command line that is
/// not UTF-8 anywhere but at the id itself still names its task.
fn task_id_in(bytes: &[u8]) -> Option<String> {
    for window in bytes.windows(TASK_ID_LEN) {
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
            // The pattern is made of ASCII only, so `from_utf8` answers `Ok`; the `Err` arm is
            // unreachable and carries no reason to carry on differently in.
            return match std::str::from_utf8(window) {
                Ok(text) => Some(text.to_owned()),
                Err(_cannot_happen) => None,
            };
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
    /// The whole-seconds mark of `/proc/<pid>/stat`, in clock ticks since the boot of the host: the
    /// same `pid` with another one is a new process, never the one of the first scan.
    start_ticks: u64,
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
    // numbered fields begin after the *last* closing parenthesis, where the comm ends, as the
    // parent-pid reader of `debug::machine` splits too. State and the counters come before utime, so
    // utime sits at the 11th place after the comm and stime at the 12th; the start ticks, the 22nd
    // field of the line as the kernel numbers them, stand at the 19th after the comm.
    let fields = stat.rsplit_once(')')?.1.split_whitespace().collect::<Vec<&str>>();
    let utime = fields.get(11).and_then(|field| field.parse::<u64>().ok())?;
    let stime = fields.get(12).and_then(|field| field.parse::<u64>().ok())?;
    let start_ticks = fields.get(19).and_then(|field| field.parse::<u64>().ok())?;
    let io = crate::debug::machine::read_proc_string_bounded(&dir.join("io"), PROCFS_READ_LIMIT)
        .await
        .ok()?;
    // The kernel writes the io fields as `<name>: <value>`; a line of another name carries nothing
    // for the reader, and a value that is not a count leaves the whole reading unreadable.
    let mut write_bytes = None;
    for line in io.lines() {
        if let Some(rest) = line.strip_prefix("write_bytes:") {
            write_bytes = Some(rest.trim().parse::<u64>().ok()?);
        }
    }
    let write_bytes = write_bytes?;
    let comm = crate::debug::machine::read_proc_string_bounded(&dir.join("comm"), PROCFS_READ_LIMIT)
        .await
        .ok()?;
    // A comm is at most 15 characters in the kernel; the report's cut bound catches anything longer.
    let comm_text = comm.trim().chars().take(15).collect();
    Some(ProcessReading {
        work_ticks: utime.saturating_add(stime),
        write_bytes,
        start_ticks,
        comm: comm_text,
        task: task_of(&dir).await,
    })
}

/// The task id of a process: the first one in its command line, else the first one in the target of
/// its working directory; without a task when neither names one. An unreadable command line falls
/// back to the working directory, which is the contracted order of the two sources.
async fn task_of(dir: &Path) -> Option<String> {
    let from_command_line = crate::debug::machine::read_proc_bounded(&dir.join("cmdline"), PROCFS_READ_LIMIT)
        .await
        .ok()
        .and_then(|raw_bytes| task_id_in(&raw_bytes));
    if let Some(task) = from_command_line {
        return Some(task);
    }
    // The cwd's target only counts after the command line did: the contracted order of the two.
    let cwd = tokio::fs::read_link(dir.join("cwd")).await.ok()?;
    task_id_in(cwd.as_os_str().as_encoded_bytes())
}

/// Every process directory of `procfs` that the service's user owns, each with its complete reading
/// or the mark that it could not be read. A directory of another user is no part of the answer, and
/// it is not counted unreadable either: only the service's own processes are. The pid order the map
/// keeps is the one ties are resolved by.
async fn snapshot(
    procfs: &Path,
    own_uid: u32,
) -> Result<std::collections::BTreeMap<u32, Option<ProcessReading>>, String> {
    let mut processes = std::collections::BTreeMap::new();
    let mut entries = tokio::fs::read_dir(procfs)
        .await
        .map_err(|source| format!("cannot read the process list of {}: {}", procfs.display(), source))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|source| format!("a process entry of {} cannot be read: {}", procfs.display(), source))?
    {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else { continue };
        // A process of another user: none of the service's business, before anything of it is read.
        match entry.metadata().await {
            Ok(metadata) if metadata.uid() == own_uid => {}
            Ok(_metadata) => continue,
            Err(_cannot_say) => continue, // an unreadable owner says nothing readable, so it is skipped
        }
        processes.insert(pid, read_process(procfs, pid).await);
    }
    Ok(processes)
}

/// The process rankings from two scans of `procfs`, a `window` apart, already taken: their
/// difference per process of the same started moment, the top five by cpu ticks and by bytes written
/// (ties by pid) and how many processes were skipped because theirs could not be read. A process that
/// appears or ends inside the window, or whose pid was taken by a new process, carries no comparable
/// pair of the same identity and is left out without an error.
///
/// # Errors
/// When the window lasts no second: a whole second is what the percentages attribute ticks to.
fn top_facts(
    ticks_per_second: std::num::NonZeroU64,
    first: &std::collections::BTreeMap<u32, Option<ProcessReading>>,
    second: &std::collections::BTreeMap<u32, Option<ProcessReading>>,
    window: std::time::Duration,
) -> Result<agent_core::hostctl::TopProcesses, String> {
    // The percentages attribute ticks to whole seconds of the window; a shorter window says nothing.
    if window.as_secs_f64() <= 0.0 {
        return Err("the sample window lasts no second".to_owned());
    }

    let mut ticks: Vec<(u32, u64)> = Vec::new();
    let mut written: Vec<(u32, u64)> = Vec::new();
    let mut unreadable = 0u32;
    for (pid, now) in second {
        let Some(before) = first.get(pid) else {
            // Not in the first scan at all: it appeared inside the window, so it is left out.
            continue;
        };
        match before.as_ref().zip(now.as_ref()) {
            Some((before, after)) if after.start_ticks == before.start_ticks => {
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
            // The pid was taken by a new process, or a partly unreadable reading, now or before: a None of
            // either end counts unreadable; a new identity is left out without a count.
            None => unreadable = unreadable.saturating_add(1),
            Some(_) => {}
        }
    }
    // Largest first, ties by the ascending pid; at most [`TOP_LINES`] lines each.
    ticks.sort_unstable_by(|(pid_a, step_a), (pid_b, step_b)| step_b.cmp(step_a).then(pid_a.cmp(pid_b)));
    written.sort_unstable_by(|(pid_a, step_a), (pid_b, step_b)| step_b.cmp(step_a).then(pid_a.cmp(pid_b)));
    ticks.truncate(TOP_LINES);
    written.truncate(TOP_LINES);

    let seconds = window.as_secs_f64();
    let ticks_per_second = ticks_per_second.get();
    #[expect(
        clippy::cast_precision_loss,
        reason = "the clock ticks per second are a small, kernel-supplied constant"
    )]
    let per_second = ticks_per_second as f64;
    let lines_cpu = ticks
        .iter()
        .filter_map(|(pid, work)| {
            let ProcessReading {
                work_ticks: _,
                write_bytes: _,
                start_ticks: _,
                comm,
                task,
            } = second.get(pid)?.as_ref()?;
            #[expect(
                clippy::cast_precision_loss,
                reason = "the tick counters are bounded procfs numbers; no window of a report holds a value that loses a fraction that matters"
            )]
            let seconds_of_work = *work as f64;
            Some(agent_core::hostctl::TopCpuProcess {
                comm: comm.clone(),
                // Per cent of one processor over the window, like `top` (a process may hold more).
                cpu_percent: seconds_of_work / (per_second * seconds) * 100.0,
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
                start_ticks: _,
                comm,
                task,
            } = second.get(pid)?.as_ref()?;
            #[expect(
                clippy::cast_precision_loss,
                reason = "the byte counters are bounded procfs numbers; no window of a report holds a value that loses a fraction that matters"
            )]
            let bytes_written = *bytes as f64;
            Some(agent_core::hostctl::TopDiskProcess {
                comm: comm.clone(),
                mb_written: (bytes_written / seconds) / BYTES_PER_MB,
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

/// The most bytes of the machine's test lock file that the reader reads.
const TEST_LOCK_READ_LIMIT: u64 = 4 * 1024;

/// The most characters of a holder's `label=` value that the report shows.
const LABEL_MAX_CHARS: usize = 64;

/// The most seconds `podman image inspect` or `git ls-remote` may take.
const LIVE_SECONDS: u64 = 10;

/// The most bytes of a helper command's output the host report keeps. `podman image inspect` and
/// `git ls-remote` print a few lines; a command that prints more comes back as its reason rather than
/// filling the report with its output.
const HELPER_MAX_BYTES: u64 = 64 * 1024;

/// How long a measurement of the `sizes` section is kept before it is measured again.
pub const SIZES_REMEASURE: Duration = Duration::from_mins(10);

/// The running image tag and the commit of `origin/main`, from `podman image inspect` and
/// `git ls-remote`, both with fixed arguments from `hostctl.toml` and a ten-second bound.
///
/// A half that cannot be read is its reason in the struct; the other half still comes back.
pub async fn live_facts(image: &str, origin: Option<&str>) -> LiveFacts {
    let running = running_tag(image).await;
    let origin = match origin {
        None => None,
        Some(url) => Some(origin_main(url).await),
    };
    LiveFacts { running, origin }
}

/// The tag of the running image (`main-<sha>`), from the `:latest` reference's `RepoTags`.
///
/// # Errors
/// When `podman image inspect` cannot run, fails, or prints no `main-<sha>` tag.
async fn running_tag(image: &str) -> Result<String, String> {
    let reference = format!("{image}:latest");
    let stdout = run_bounded(
        "podman",
        &["image", "inspect", "--format", "{{json .RepoTags}}", reference.as_str()],
        LIVE_SECONDS,
    )
    .await?;
    let tags: Vec<String> = serde_json::from_str(stdout.trim())
        .map_err(|source| format!("podman image inspect printed no list of tags: {source}"))?;
    tags.iter()
        .find_map(|tag| {
            // The tag's own name is after the last colon of the reference; a registry port also has
            // a colon, so the last one is the tag separator.
            let short = tag.rsplit(':').next()?;
            short.starts_with("main-").then(|| short.to_owned())
        })
        .ok_or_else(|| format!("the image {reference} has no main-<sha> tag"))
}

/// The commit `refs/heads/main` names on the origin, from `git ls-remote`.
///
/// # Errors
/// When `git ls-remote` cannot run, fails, or prints no `refs/heads/main`.
async fn origin_main(url: &str) -> Result<String, String> {
    let stdout = run_bounded("git", &["ls-remote", url, "refs/heads/main"], LIVE_SECONDS).await?;
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(sha), Some(reference)) = (fields.next(), fields.next())
            && reference == "refs/heads/main"
        {
            return Ok(sha.to_owned());
        }
    }
    Err("git ls-remote printed no refs/heads/main".to_owned())
}

/// Runs `program` with `args` — never through a shell — and returns its stdout, bounded to `seconds`
/// and to [`HELPER_MAX_BYTES`].
///
/// # Errors
/// When the program cannot run, fails, prints more than the byte cap, or runs past `seconds`; a
/// program that runs past its bound is killed with its whole process group. The program's own stderr
/// is logged and kept out of the reason.
async fn run_bounded(program: &str, args: &[&str], seconds: u64) -> Result<String, String> {
    let mut command = tokio::process::Command::new(program);
    command.args(args);
    let limits = CaptureLimits {
        timeout: Duration::from_secs(seconds),
        max_bytes: HELPER_MAX_BYTES,
    };
    let captured = match capture(command, limits).await {
        Ok(captured) => captured,
        Err(CaptureError::Timeout { .. }) => {
            return Err(format!("{program} took more than {seconds} seconds"));
        }
        Err(source) => return Err(format!("cannot run {program}: {}", error_chain(&source))),
    };
    if captured.stdout.dropped > 0 || captured.stderr.dropped > 0 {
        return Err(format!("{program} printed more than {HELPER_MAX_BYTES} bytes"));
    }
    if !captured.exit.succeeded() {
        tracing::debug!(
            program,
            stderr = %String::from_utf8_lossy(&captured.stderr.bytes).trim(),
            "the helper command of the host report failed"
        );
        return Err(format!("{program} failed"));
    }
    Ok(String::from_utf8_lossy(&captured.stdout.bytes).into_owned())
}

/// The holder of the machine's test lock, from the lock file at `path`: its label, the task id its
/// `dir=` line names and the age of the file. No path of the lock file or of the holder's directory
/// comes back.
///
/// # Errors
/// When the lock file exists but cannot be read, is not text, is larger than the reader's 4 KiB
/// bound, or its time cannot be read; the reason names no path.
pub async fn test_lock_facts(path: &Path) -> Result<TestLockFacts, String> {
    let Some(text) = read_test_lock(path).await? else {
        return Ok(TestLockFacts { holder: None });
    };
    let holder = lock_holder(&text, age_minutes(path).await)?;
    Ok(TestLockFacts { holder: Some(holder) })
}

/// The holder of the lock, from the text of the lock file and the age of the file.
///
/// # Errors
/// When the lock file's age could not be read: the report invents no age for the holder.
fn lock_holder(text: &str, minutes: Option<u64>) -> Result<TestLockHolder, String> {
    let minutes = minutes.ok_or_else(|| String::from("the test lock file has no readable modification time"))?;
    Ok(TestLockHolder {
        label: label(text),
        task: field(text, "dir").and_then(|dir| task_id(&dir)),
        minutes,
    })
}

/// The holder's label, from the `label=` line: at most [`LABEL_MAX_CHARS`] printable characters.
/// `unknown` when the file names no label or no printable character of one.
fn label(text: &str) -> String {
    let bounded: String = field(text, "label")
        .unwrap_or_default()
        .chars()
        .filter(|character| character.is_ascii_graphic() || *character == ' ')
        .take(LABEL_MAX_CHARS)
        .collect();
    if bounded.is_empty() {
        String::from("unknown")
    } else {
        bounded
    }
}

/// The text of the lock file at `path`, bounded to [`TEST_LOCK_READ_LIMIT`]; `None` when there is no
/// file, so the lock is free.
///
/// # Errors
/// When the file cannot be read or is larger than the bound; the reason names no path.
async fn read_test_lock(path: &Path) -> Result<Option<String>, String> {
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(format!("cannot open the test lock file: {source}")),
    };
    let mut limited = tokio::io::AsyncReadExt::take(file, TEST_LOCK_READ_LIMIT.saturating_add(1));
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut limited, &mut bytes)
        .await
        .map_err(|source| format!("cannot read the test lock file: {source}"))?;
    let read = u64::try_from(bytes.len()).map_err(|_conversion| String::from("the test lock read is too large"))?;
    if read > TEST_LOCK_READ_LIMIT {
        return Err(format!(
            "the test lock file is larger than {TEST_LOCK_READ_LIMIT} bytes"
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_not_utf8| String::from("the test lock file is not text"))
}

/// The value of the first `<name>=` line of the lock file, when it has one.
fn field(text: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    text.lines()
        .find_map(|line| line.strip_prefix(prefix.as_str()).map(str::to_owned))
}

/// How many whole minutes ago `path` was last written; `None` when its time cannot be read.
async fn age_minutes(path: &Path) -> Option<u64> {
    let modified = tokio::fs::metadata(path).await.ok()?.modified().ok()?;
    let age = SystemTime::now().duration_since(modified).unwrap_or_default();
    Some(age.as_secs() / 60)
}

/// The id of the task named in a holder's `dir=` line, in the shape `task-<8 digits>-<6 digits>-<4
/// lowercase alphanumerics>`; `None` when the line names none. Nothing else of the path comes back.
fn task_id(dir: &str) -> Option<String> {
    for (start, _) in dir.match_indices("task-") {
        let rest = dir.get(start..)?;
        if let Some(length) = task_id_len(rest) {
            return dir.get(start..start.checked_add(length)?).map(str::to_owned);
        }
    }
    None
}

/// The length of a task id at the start of `text`, when `text` starts with one.
fn task_id_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if !text.starts_with("task-") {
        return None;
    }
    let mut index = skip_digits(bytes, "task-".len(), 8)?;
    if bytes.get(index)? != &b'-' {
        return None;
    }
    index = skip_digits(bytes, index + 1, 6)?;
    if bytes.get(index)? != &b'-' {
        return None;
    }
    index += 1;
    for _ in 0..4 {
        let byte = *bytes.get(index)?;
        if !(byte.is_ascii_lowercase() || byte.is_ascii_digit()) {
            return None;
        }
        index += 1;
    }
    Some(index)
}

/// Advances past `count` ASCII digits at `bytes[start..]`; `None` when fewer than `count` follow.
fn skip_digits(bytes: &[u8], start: usize, count: usize) -> Option<usize> {
    let mut index = start;
    for _ in 0..count {
        if !bytes.get(index)?.is_ascii_digit() {
            return None;
        }
        index += 1;
    }
    Some(index)
}

/// The service's memory of the last `sizes` measurement: the walk runs at most once every
/// [`SIZES_REMEASURE`], and the report prints the age of the measurement it shows.
#[derive(Debug, Default)]
pub struct SizesCache {
    /// The last measurement and its moment, when one was taken.
    last: std::sync::Mutex<Option<(Instant, SizesFacts)>>,
}

impl SizesCache {
    /// A cache with no measurement yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The sizes of `home` at `now`: the last measurement when it is younger than [`SIZES_REMEASURE`],
    /// otherwise a fresh walk.
    ///
    /// # Errors
    /// When a build directory cannot be walked or a history file cannot be read.
    pub async fn sizes(&self, now: Instant, home: &Path) -> Result<SizesFacts, String> {
        if let Some(facts) = self.cached(now) {
            return Ok(facts);
        }
        let facts = SizesFacts {
            verify: walk_size(&home.join("verify")).await?,
            history: history_size(home).await?,
            measured_minutes: 0,
        };
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some((now, facts.clone()));
        Ok(facts)
    }

    /// The remembered measurement at `now` when it is younger than [`SIZES_REMEASURE`], with its age
    /// filled in; `None` when there is none or it is old enough to measure again.
    fn cached(&self, now: Instant) -> Option<SizesFacts> {
        let guard = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let (taken, facts) = guard.as_ref()?;
        let age = now.saturating_duration_since(*taken);
        if age >= SIZES_REMEASURE {
            return None;
        }
        let mut facts = facts.clone();
        facts.measured_minutes = age.as_secs() / 60;
        Some(facts)
    }
}

/// The size of one directory in GiB, from the bounded walk; `complete` is `false` when the walk
/// stopped at its bound, so the size is a lower bound.
///
/// # Errors
/// When the walk fails; the reason names no path and the detail is logged.
async fn walk_size(path: &Path) -> Result<SizeFacts, String> {
    let size = crate::debug::machine::directory_size_capped(path)
        .await
        .map_err(|error| {
            tracing::debug!(
                path = %path.display(),
                reason = %error_chain(&error),
                "the size walk of a build directory failed"
            );
            String::from("cannot measure a build directory")
        })?;
    Ok(SizeFacts {
        gib: bytes_in_gib(size.bytes),
        complete: size.complete,
    })
}

/// `history.db` and `history.db-wal` of `home` together, in GiB; a file that does not exist counts as
/// no bytes.
///
/// # Errors
/// When an existing file cannot be read; the reason names no path and the detail is logged.
async fn history_size(home: &Path) -> Result<SizeFacts, String> {
    let mut bytes = 0_u64;
    for name in ["history.db", "history.db-wal"] {
        let path = home.join(name);
        match tokio::fs::metadata(&path).await {
            Ok(meta) => {
                bytes = bytes
                    .checked_add(meta.len())
                    .ok_or_else(|| String::from("the history is larger than u64 bytes"))?;
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                tracing::debug!(
                    path = %path.display(),
                    reason = %source,
                    "the size of a history file could not be read"
                );
                return Err(String::from("cannot read the history"));
            }
        }
    }
    Ok(SizeFacts {
        gib: bytes_in_gib(bytes),
        complete: true,
    })
}

/// Gathers every section of the host report in one struct.
///
/// The CPU split and the process rankings are taken live in one shared sample window: two reads of
/// `/proc/stat` and two process scans a `window` apart, around one wait. A section that cannot be
/// read is its reason in the struct; the report names it and keeps the others.
pub async fn gather(
    procfs: &Path,
    home: &Path,
    provider: Arc<dyn StatvfsProvider>,
    window: Duration,
    units: &[String],
) -> agent_core::hostctl::HostFacts {
    // The top percentages count their ticks by the same ticks-per-second the other cpu numbers use;
    // the two scans run in the same window as the cpu split's two reads, around one wait.
    let ticks = crate::debug::machine::clock_ticks_per_second().await;
    let sample = sample_window(
        procfs,
        ticks.as_ref().ok().copied(),
        rustix::process::getuid().as_raw(),
        window,
        |window| Box::pin(async move { tokio::time::sleep(window).await }),
    )
    .await;
    let top = match ticks {
        // A ticks query that failed is the whole top section's reason; the clock's error says why.
        Err(error) => Err(format!("clock ticks per second unavailable: {}", error_chain(&error))),
        Ok(_) => sample.top,
    };
    agent_core::hostctl::HostFacts {
        load: load_facts(procfs).await,
        cpu: sample.cpu,
        memory: memory_facts(procfs).await,
        disk: disk_facts(home, provider).await,
        // The service's own line is appended by the caller, which knows its version and its start.
        services: Ok(unit_lines(units).await),
        top,
    }
}

#[cfg(test)]
mod tests;
