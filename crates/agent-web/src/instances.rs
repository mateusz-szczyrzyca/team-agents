//! The page `/instances`: this host's name, uptime, load, CPU use, memory and swap, its real file systems and the
//! size of `AGENTS_HOME`. The page is built from a list of hosts that holds one entry today, so that more hosts can
//! come later. Read-only: the readings come from `/proc` and `statvfs`, and nothing is written.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use agent_runtime::disk::gibibytes_text;
use agent_runtime::store::Home;

use crate::html::{Html, Markup};
use crate::worktrees::{Outcome, SizeCache, measure_size, refresh_with};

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

/// Why the host cannot be read. The messages name the file, never its content.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    /// A file of `/proc` cannot be read.
    #[error("cannot read {path}")]
    Read {
        /// The file.
        path: &'static str,
        /// The operating system's reason.
        #[source]
        source: std::io::Error,
    },
    /// A file of `/proc` holds something else than the reading.
    #[error("cannot understand {path}")]
    Parse {
        /// The file.
        path: &'static str,
        /// What is wrong with it.
        #[source]
        source: ParseError,
    },
    /// The blocking task that reads the host stopped without an answer.
    #[error("the reading of the host stopped")]
    Task(#[source] tokio::task::JoinError),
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

/// The kinds of file system that are not storage: the kernel's own, memory-backed and container layers, and the
/// FUSE views of the desktop (`fuse.portal`, `fuse.gvfsd-fuse`). A kind that is missing here is still left out by
/// [`read_disks`] when it has no blocks.
const VIRTUAL_TYPES: [&str; 27] = [
    "autofs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fuse.gvfsd-fuse",
    "fuse.portal",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nsfs",
    "overlay",
    "proc",
    "pstore",
    "ramfs",
    "securityfs",
    "selinuxfs",
    "squashfs",
    "sysfs",
    "tmpfs",
    "tracefs",
    "rpc_pipefs",
];

/// The number of state counters of the line `cpu` that count towards the total; the guest counters after them are
/// already part of `user` and `nice`.
const CPU_STATES: usize = 8;

/// Splits `line` into whitespace-separated counters named `field` in an error.
fn counters(line: &str, field: &'static str) -> Result<Vec<u64>, ParseError> {
    line.split_whitespace()
        .map(|word| {
            word.parse::<u64>()
                .map_err(|source| ParseError::Number { field, source })
        })
        .collect()
}

/// Reads the counters of the line `cpu` of `/proc/stat`.
///
/// # Errors
/// [`ParseError::Missing`] without the line or with fewer counters than the idle ones, [`ParseError::Number`] for a
/// counter that is not a number.
pub(crate) fn parse_cpu_stat(text: &str) -> Result<CpuTimes, ParseError> {
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("cpu "))
        .ok_or(ParseError::Missing { field: "cpu line" })?;
    let states = counters(line, "cpu counter")?;
    let counted = states.get(..CPU_STATES.min(states.len())).unwrap_or_default();
    let idle = states
        .get(3)
        .copied()
        .ok_or(ParseError::Missing { field: "idle counter" })?
        .saturating_add(states.get(4).copied().unwrap_or(0));
    Ok(CpuTimes {
        total: counted.iter().fold(0, |sum: u64, tick| sum.saturating_add(*tick)),
        idle,
    })
}

/// The CPU use between two readings; `None` when no tick passed or a counter went back.
pub(crate) fn cpu_use(before: CpuTimes, after: CpuTimes) -> Option<Tenths> {
    let total = after.total.checked_sub(before.total).filter(|ticks| *ticks > 0)?;
    let idle = after.idle.checked_sub(before.idle)?;
    let busy = total.checked_sub(idle)?;
    let tenths = busy.checked_mul(1000)?.checked_div(total)?;
    u16::try_from(tenths).ok().map(Tenths)
}

/// The kibibytes of the line `name:` of `/proc/meminfo`.
fn meminfo_field(text: &str, name: &'static str) -> Result<u64, ParseError> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|rest| rest.split_whitespace().next())
        .ok_or(ParseError::Missing { field: name })?;
    value
        .parse::<u64>()
        .map_err(|source| ParseError::Number { field: name, source })
}

/// Reads memory and swap from `/proc/meminfo`.
///
/// # Errors
/// [`ParseError::Missing`] for a line the text lacks, [`ParseError::Number`] for a value that is not a number.
pub(crate) fn parse_meminfo(text: &str) -> Result<Memory, ParseError> {
    Ok(Memory {
        total: meminfo_field(text, "MemTotal")?,
        available: meminfo_field(text, "MemAvailable")?,
        swap_total: meminfo_field(text, "SwapTotal")?,
        swap_free: meminfo_field(text, "SwapFree")?,
    })
}

/// Reads `/proc/loadavg`.
///
/// # Errors
/// [`ParseError::Missing`] for fewer than three averages, [`ParseError::Decimal`] for one that is not a number.
pub(crate) fn parse_loadavg(text: &str) -> Result<Load, ParseError> {
    let mut words = text.split_whitespace();
    let mut next = || -> Result<f64, ParseError> {
        words
            .next()
            .ok_or(ParseError::Missing { field: "load" })?
            .parse::<f64>()
            .map_err(|source| ParseError::Decimal { field: "load", source })
    };
    Ok(Load {
        one: next()?,
        five: next()?,
        fifteen: next()?,
    })
}

/// Reads `/proc/uptime`, whole seconds.
///
/// # Errors
/// [`ParseError::Missing`] for an empty text, [`ParseError::Decimal`] for a first field that is not a number.
pub(crate) fn parse_uptime(text: &str) -> Result<Duration, ParseError> {
    let seconds = text
        .split_whitespace()
        .next()
        .ok_or(ParseError::Missing { field: "uptime" })?
        .parse::<f64>()
        .map_err(|source| ParseError::Decimal {
            field: "uptime",
            source,
        })?;
    Ok(Duration::from_secs(whole_seconds(seconds)))
}

/// The whole seconds of `seconds`, rounded down; a negative or huge value gives zero or the largest count.
fn whole_seconds(seconds: f64) -> u64 {
    Duration::try_from_secs_f64(seconds.max(0.0)).map_or(u64::MAX, |duration| duration.as_secs())
}

/// Undoes the octal escapes `\040` (space), `\011`, `\012` and `\134` that the kernel puts in a mount point.
fn unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.find('\\') {
        out.push_str(rest.get(..at).unwrap_or_default());
        let tail = rest.get(at + 1..).unwrap_or_default();
        let decoded = tail
            .get(..3)
            .and_then(|digits| u8::from_str_radix(digits, 8).ok())
            .map(char::from);
        if let Some(character) = decoded {
            out.push(character);
            rest = tail.get(3..).unwrap_or_default();
        } else {
            out.push('\\');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// The real file systems of `/proc/self/mounts`: virtual kinds and a second mount of a device are left out. Only a
/// source that is a path names a device; `none`, `fuse` and the like are shared by different file systems.
pub(crate) fn parse_mounts(text: &str) -> Vec<Mount> {
    let mut mounts: Vec<Mount> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(source), Some(point), Some(fs_type)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let source = unescape(source);
        let second_mount = source.starts_with('/') && mounts.iter().any(|mount| mount.source == source);
        if VIRTUAL_TYPES.contains(&fs_type) || second_mount {
            continue;
        }
        mounts.push(Mount {
            source,
            point: PathBuf::from(unescape(point)),
            fs_type: fs_type.to_owned(),
        });
    }
    mounts
}

/// The CPU readings the background task keeps.
#[derive(Debug, Default)]
pub(crate) struct CpuSampler {
    /// The readings; the lock guards only them.
    interval: Mutex<Interval>,
}

/// The two readings that bound the CPU interval.
#[derive(Debug, Default)]
struct Interval {
    /// The start of the interval.
    previous: Option<(Instant, CpuTimes)>,
    /// The end of the interval.
    latest: Option<(Instant, CpuTimes)>,
}

impl CpuSampler {
    /// Records a reading taken at `now` and answers the CPU use of the interval it ends; `None` while only one
    /// reading exists. A reading less than [`CPU_INTERVAL`] after the last one does not move the interval: the
    /// answer is the last full interval's. A reading [`STALE_AFTER`] or more after the last one starts a new
    /// interval: an average over minutes is not the use now.
    pub(crate) fn observe(&self, now: Instant, times: CpuTimes) -> Option<Tenths> {
        let mut readings = self.readings();
        match readings.latest {
            None => readings.latest = Some((now, times)),
            Some((at, _)) if now.saturating_duration_since(at) >= STALE_AFTER => {
                readings.previous = None;
                readings.latest = Some((now, times));
            }
            Some((at, _)) if now.saturating_duration_since(at) >= CPU_INTERVAL => {
                readings.previous = readings.latest;
                readings.latest = Some((now, times));
            }
            Some(_) => {}
        }
        let ((_, before), (_, after)) = (readings.previous?, readings.latest?);
        cpu_use(before, after)
    }

    /// The CPU use of the last full interval at `now`; `None` when there is none or its end is older than
    /// [`STALE_AFTER`].
    pub(crate) fn current(&self, now: Instant) -> Option<Tenths> {
        let readings = self.readings();
        let ((_, before), (end, after)) = (readings.previous?, readings.latest?);
        if now.saturating_duration_since(end) >= STALE_AFTER {
            return None;
        }
        cpu_use(before, after)
    }

    /// Drops the readings: the next reading starts a new interval.
    pub(crate) fn forget(&self) {
        *self.readings() = Interval::default();
    }

    /// The readings. The lock guards plain copies, so a poisoned one is still consistent.
    fn readings(&self) -> MutexGuard<'_, Interval> {
        self.interval.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The age after which the end of an interval no longer describes the present: the background task reads every
/// [`CPU_INTERVAL`], so a reading this old means it is not running.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(5);

/// The text of a duration as days, hours and minutes.
fn uptime_text(uptime: Duration) -> String {
    let minutes = uptime.as_secs() / 60;
    format!("{} d {} h {} min", minutes / 1440, minutes % 1440 / 60, minutes % 60)
}

/// The text of `kib` kibibytes in gibibytes.
fn kib_text(kib: u64) -> String {
    gibibytes_text(kib.saturating_mul(1024))
}

/// Writes a cell of the metric `metric` with the data attributes `data` (already escaped) and the text `text`.
fn metric(html: &mut Html, metric: &'static str, label: &'static str, data: &[(&'static str, String)], text: &str) {
    html.raw("<tr data-metric=\"").raw(metric).raw("\"");
    for (name, value) in data {
        html.raw(" data-").raw(name).raw("=\"").attr(value).raw("\"");
    }
    html.raw("><th>")
        .raw(label)
        .raw("</th><td>")
        .text(text)
        .raw("</td></tr>");
}

/// The HTML of the page: one section for each host, in a block that reloads on every tick.
pub(crate) fn markup(hosts: &[Host]) -> Markup {
    let mut html = Html::new();
    html.raw("<div id=\"host-list\" hx-get=\"/fragment/instances\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"><h1>Instances</h1>");
    for host in hosts {
        write_host(&mut html, host);
    }
    html.raw("</div>");
    html.finish()
}

/// Writes the section of one host.
fn write_host(html: &mut Html, host: &Host) {
    html.raw("<section class=\"host\" data-host=\"")
        .attr(&host.name)
        .raw("\"><h2>")
        .text(&host.name)
        .raw("</h2><table class=\"readings\"><tbody>");
    let uptime = host.uptime.as_secs();
    metric_uptime(html, uptime, host.uptime);
    let load = format!("{:.2} {:.2} {:.2}", host.load.one, host.load.five, host.load.fifteen);
    metric(html, "load", "Load (1, 5, 15 min)", &[], &load);
    let (cpu_value, cpu_text) = host.cpu.map_or(("none".to_owned(), "measuring".to_owned()), |tenths| {
        (tenths.0.to_string(), format!("{}.{} %", tenths.0 / 10, tenths.0 % 10))
    });
    metric(html, "cpu", "CPU use", &[("value", cpu_value)], &cpu_text);
    let memory = host.memory;
    let used = memory.total.saturating_sub(memory.available);
    let counts = |used: u64, total: u64| [("used", used.to_string()), ("total", total.to_string())];
    metric(
        html,
        "memory",
        "Memory used",
        &counts(used, memory.total),
        &format!("{} of {}", kib_text(used), kib_text(memory.total)),
    );
    let swap_used = memory.swap_total.saturating_sub(memory.swap_free);
    metric(
        html,
        "swap",
        "Swap used",
        &counts(swap_used, memory.swap_total),
        &format!("{} of {}", kib_text(swap_used), kib_text(memory.swap_total)),
    );
    write_home(html, host.home.as_ref());
    html.raw("</tbody></table><table class=\"disks\"><thead><tr><th>File system</th><th>Mount</th><th>Size</th><th>Used</th><th>Free</th></tr></thead><tbody>");
    for disk in &host.disks {
        write_disk(html, disk);
    }
    html.raw("</tbody></table></section>");
}

/// Writes the uptime row.
fn metric_uptime(html: &mut Html, seconds: u64, uptime: Duration) {
    metric(
        html,
        "uptime",
        "Uptime",
        &[("value", seconds.to_string())],
        &uptime_text(uptime),
    );
}

/// Writes the row of the size of `AGENTS_HOME`.
fn write_home(html: &mut Html, home: Option<&Outcome>) {
    match home {
        Some(Outcome::Measured(measured)) => metric(
            html,
            "home-size",
            "AGENTS_HOME size",
            &[("state", "measured".to_owned()), ("bytes", measured.bytes.to_string())],
            &gibibytes_text(measured.bytes),
        ),
        Some(Outcome::Failed(failure)) => metric(
            html,
            "home-size",
            "AGENTS_HOME size",
            &[("state", "failed".to_owned())],
            &format!("cannot be measured: {}", failure.text()),
        ),
        None => metric(
            html,
            "home-size",
            "AGENTS_HOME size",
            &[("state", "measuring".to_owned())],
            "measuring",
        ),
    }
}

/// Writes the row of a file system.
fn write_disk(html: &mut Html, disk: &Disk) {
    let point = disk.mount.point.display().to_string();
    html.raw("<tr data-mount=\"").attr(&point);
    let (total, used, free) = match disk.usage {
        Usage::Known { total, free } => {
            html.raw("\" data-total=\"")
                .attr(&total.to_string())
                .raw("\" data-free=\"")
                .attr(&free.to_string());
            (
                gibibytes_text(total),
                gibibytes_text(total.saturating_sub(free)),
                gibibytes_text(free),
            )
        }
        Usage::Unreadable => {
            html.raw("\" data-total=\"unreadable");
            let text = "unreadable".to_owned();
            (text.clone(), text.clone(), text)
        }
    };
    html.raw("\"><td data-label=\"File system\">")
        .text(&disk.mount.source)
        .raw(" (")
        .text(&disk.mount.fs_type)
        .raw(")</td>");
    html.raw("<td data-label=\"Mount\">").text(&point).raw("</td>");
    for (label, text) in [("Size", total), ("Used", used), ("Free", free)] {
        html.raw("<td data-label=\"")
            .raw(label)
            .raw("\">")
            .text(&text)
            .raw("</td>");
    }
    html.raw("</tr>");
}

/// The text of the file `path` of `/proc`.
fn proc_text(path: &'static str) -> Result<String, ReadError> {
    std::fs::read_to_string(path).map_err(|source| ReadError::Read { path, source })
}

/// Reads and parses the file `path` of `/proc` with `parse`.
fn proc_reading<T>(path: &'static str, parse: fn(&str) -> Result<T, ParseError>) -> Result<T, ReadError> {
    parse(&proc_text(path)?).map_err(|source| ReadError::Parse { path, source })
}

/// The CPU counters now.
fn read_cpu() -> Result<CpuTimes, ReadError> {
    proc_reading("/proc/stat", parse_cpu_stat)
}

/// The size and the space a user can still write (`f_bavail`, not the root's `f_bfree`) that `stat` reports.
fn usage_of(stat: &rustix::fs::StatVfs) -> Usage {
    Usage::Known {
        total: stat.f_blocks.saturating_mul(stat.f_frsize),
        free: stat.f_bavail.saturating_mul(stat.f_frsize),
    }
}

/// The size and free space of the file system at `mount`.
fn usage(mount: &Mount) -> Usage {
    match rustix::fs::statvfs(&mount.point) {
        Ok(stat) => usage_of(&stat),
        // A mount the dashboard may not read is shown as `unreadable`; that is the page's answer, not a lost error.
        Err(_unreadable) => Usage::Unreadable,
    }
}

/// The listed disks of `mounts`: one with no blocks is a kernel pseudo file system that the kind list misses and is
/// left out, as `df` does; one that cannot be read is kept and shown as such.
pub(crate) fn read_disks(mounts: Vec<Mount>) -> Vec<Disk> {
    mounts
        .into_iter()
        .map(|mount| Disk {
            usage: usage(&mount),
            mount,
        })
        .filter(|disk| disk.usage != Usage::Known { total: 0, free: 0 })
        .collect()
}

/// Reads this host, with `cpu` as its CPU use and `home` as the cached size of `AGENTS_HOME`.
fn read_host(cpu: Option<Tenths>, home: Option<Outcome>) -> Result<Host, ReadError> {
    let name = proc_text("/proc/sys/kernel/hostname")?.trim().to_owned();
    Ok(Host {
        name,
        uptime: proc_reading("/proc/uptime", parse_uptime)?,
        load: proc_reading("/proc/loadavg", parse_loadavg)?,
        cpu,
        memory: proc_reading("/proc/meminfo", parse_meminfo)?,
        disks: read_disks(parse_mounts(&proc_text("/proc/self/mounts")?)),
        home,
    })
}

/// Runs the blocking `read` off the async workers.
async fn blocking<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, ReadError> + Send + 'static,
) -> Result<T, ReadError> {
    tokio::task::spawn_blocking(read).await.map_err(ReadError::Task)?
}

/// What the page keeps between two requests: the CPU readings, the task that takes them and the size of
/// `AGENTS_HOME`.
#[derive(Debug, Default)]
pub(crate) struct Readings {
    /// The CPU readings, shared with the background task.
    sampler: Arc<CpuSampler>,
    /// The background task that reads `/proc/stat`; empty until it starts and after [`Readings::stop`] took it.
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The cached size of `AGENTS_HOME`, measured in the background.
    sizes: Arc<SizeCache>,
}

impl Readings {
    /// Starts the background task that reads `/proc/stat` every [`CPU_INTERVAL`], once; answers whether the task
    /// runs. Outside a tokio runtime it cannot start and answers `false`: the first request inside one starts it.
    pub(crate) fn ensure_sampler(&self) -> bool {
        let mut slot = self.task_slot();
        if slot.is_some() {
            return true;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return false;
        };
        *slot = Some(runtime.spawn(sample_forever(Arc::clone(&self.sampler))));
        true
    }

    /// Whether the background task is started and has not ended; the tests' way to see that the sampler runs.
    #[cfg(test)]
    pub(crate) fn sampler_running(&self) -> bool {
        self.task_slot().as_ref().is_some_and(|task| !task.is_finished())
    }

    /// Stops the background task and waits for it to end, so that a failure of the task is seen.
    ///
    /// # Errors
    /// [`SamplerError::Panicked`] when the task had panicked before it was stopped.
    pub(crate) async fn stop(&self) -> Result<(), SamplerError> {
        // Taken out of the slot first: the guard must not be held across the await.
        let task = self.task_slot().take();
        let Some(task) = task else {
            return Ok(());
        };
        task.abort();
        join_sampler(task).await
    }

    /// The slot of the task. A holder that panicked leaves only a handle behind, which is still sound to use.
    fn task_slot(&self) -> MutexGuard<'_, Option<tokio::task::JoinHandle<()>>> {
        self.task.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The CPU use of the last full interval, now.
    pub(crate) fn cpu_now(&self) -> Option<Tenths> {
        self.sampler.current(Instant::now())
    }
}

/// Why the background sampler did not end cleanly.
#[derive(Debug, thiserror::Error)]
pub enum SamplerError {
    /// The task panicked: the readings stopped without notice.
    #[error("the CPU sampler task panicked")]
    Panicked(#[source] tokio::task::JoinError),
}

/// Waits for the ended `task` and says how it ended; a task that was cancelled ended as asked.
///
/// # Errors
/// [`SamplerError::Panicked`] when the task panicked.
async fn join_sampler(task: tokio::task::JoinHandle<()>) -> Result<(), SamplerError> {
    match task.await {
        Ok(()) => Ok(()),
        Err(ended) if ended.is_cancelled() => Ok(()),
        Err(panicked) => Err(SamplerError::Panicked(panicked)),
    }
}

impl Drop for Readings {
    /// Aborts a task that [`Readings::stop`] did not join. A drop cannot await: this is the path of a cancelled
    /// server, where nobody is left to read a failure.
    fn drop(&mut self) {
        let slot = self.task.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(task) = slot.take() {
            task.abort();
        }
    }
}

/// Reads `/proc/stat` into `sampler` every [`CPU_INTERVAL`], for as long as the task lives. A reading that fails
/// drops the readings: the page then reads for itself and shows the error, so nothing is lost silently.
async fn sample_forever(sampler: Arc<CpuSampler>) {
    loop {
        match blocking(read_cpu).await {
            Ok(times) => {
                sampler.observe(Instant::now(), times);
            }
            Err(_unreadable) => sampler.forget(),
        }
        tokio::time::sleep(CPU_INTERVAL).await;
    }
}

/// The page's block: this host, read now. The CPU use is the last interval of the background sampler; before it has
/// one (the first request after the start) the request takes the two readings itself, [`CPU_INTERVAL`] apart.
///
/// # Errors
/// [`ReadError`] when a file of `/proc` cannot be read or understood.
pub(crate) async fn block(home: &Home, readings: &Readings) -> Result<Markup, ReadError> {
    readings.ensure_sampler();
    let (sampler, sizes) = (&readings.sampler, &readings.sizes);
    let mut cpu = readings.cpu_now();
    if cpu.is_none() {
        sampler.observe(Instant::now(), blocking(read_cpu).await?);
        tokio::time::sleep(CPU_INTERVAL).await;
        cpu = sampler.observe(Instant::now(), blocking(read_cpu).await?);
    }
    // A home that is a symbolic link is measured as the directory it names. One that cannot be resolved is measured
    // as given: the measurement then fails and the page says so.
    let root: PathBuf = tokio::fs::canonicalize(home.root())
        .await
        .unwrap_or_else(|_unresolved| home.root().to_owned());
    refresh_with(sizes, std::slice::from_ref(&root), Instant::now(), measure_size);
    let outcome = sizes.outcome(Path::new(&root));
    let host = blocking(move || read_host(cpu, outcome)).await?;
    Ok(markup(&[host]))
}

#[cfg(test)]
mod tests;
