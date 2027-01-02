//! The facts of the host for `agent hostctl host`: load, CPU, memory, disk, the services, the running
//! image against `origin/main`, the machine's test lock and the sizes of the build directory and the
//! history.
//!
//! It reuses the readers of `crate::debug::machine` (kept `pub(crate)`; the statvfs provider and its
//! system default are re-exported here), from an injectable procfs root, an injectable
//! statvfs provider and an injectable sample window, so that tests read a fake procfs and never the
//! real machine's numbers. A section that cannot be read comes back as the reason for its
//! `not readable` line; the other sections are still given.

use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use agent_core::hostctl::{
    CpuFacts, DiskFacts, LiveFacts, LoadFacts, MemoryFacts, SizeFacts, SizesFacts, TestLockFacts, TestLockHolder,
};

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

/// The most characters of a holder's `label=` value that the report shows.
const LABEL_MAX_CHARS: usize = 64;

/// The most seconds `podman image inspect` or `git ls-remote` may take.
const LIVE_SECONDS: u64 = 10;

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

/// Runs `program` with `args` — never through a shell — and returns its stdout, bounded to `seconds`.
///
/// # Errors
/// When the program cannot run, fails, or runs past `seconds`. The program's own stderr is logged
/// and kept out of the reason.
async fn run_bounded(program: &str, args: &[&str], seconds: u64) -> Result<String, String> {
    let mut command = tokio::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = match tokio::time::timeout(Duration::from_secs(seconds), command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(source)) => return Err(format!("cannot run {program}: {source}")),
        Err(_elapsed) => return Err(format!("{program} took more than {seconds} seconds")),
    };
    if !output.status.success() {
        tracing::debug!(
            program,
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "the helper command of the host report failed"
        );
        return Err(format!("{program} failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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
