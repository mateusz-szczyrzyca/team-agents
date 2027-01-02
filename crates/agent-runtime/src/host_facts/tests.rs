//! Unit tests of the host facts readers, against a fake procfs and a fake statvfs provider.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use agent_core::hostctl::{
    CpuFacts, DiskFacts, LoadFacts, MemoryFacts, TestLockFacts, TopCpuProcess, TopDiskProcess, TopProcesses,
};

use crate::debug::machine::{StatvfsProvider, StatvfsStats};

use super::into_lines;
use super::run_bounded;
use super::{SIZES_REMEASURE, SizesCache, disk_facts, load_facts, memory_facts, sample_window, test_lock_facts};

/// Writes a procfs file with `content` in `root`.
fn write(root: &Path, name: &str, content: &str) {
    std::fs::write(root.join(name), content).expect("the fake procfs file is written");
}

#[tokio::test]
async fn cpu_split_comes_from_two_reads_of_proc_stat() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stat = dir.path().join("stat");
    write(
        dir.path(),
        "stat",
        "cpu  100 0 0 0 0 0 0 0 0 0\nprocs_running 4\nprocs_blocked 1\n",
    );
    // The window is 0, so the wait is the only place where the fake's cpu line can change between the reads.
    let rewrite = move |_: Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::write(
                stat,
                "cpu  300 0 0 700 100 0 0 0 0 0\nprocs_running 7\nprocs_blocked 3\n",
            )
            .expect("the second stat is written");
        })
    };
    let facts = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        Duration::ZERO,
        rewrite,
    )
    .await
    .cpu
    .expect("the cpu facts are read");
    assert_eq!(
        facts,
        CpuFacts {
            busy_percent: 20.0,
            idle_percent: 70.0,
            wait_percent: 10.0,
            blocked: 3,
            sample_seconds: 0,
        }
    );
}

#[tokio::test]
async fn the_load_averages_come_from_loadavg() {
    let dir = tempfile::tempdir().expect("temp dir");
    write(dir.path(), "loadavg", "50.12 74.50 105.87 5/918 21999\n");
    assert_eq!(
        load_facts(dir.path()).await.expect("the load averages are read"),
        LoadFacts {
            one: 50.12,
            five: 74.5,
            fifteen: 105.87,
            cpus: u32::try_from(std::thread::available_parallelism().expect("cpu count").get())
                .expect("cpu count in u32"),
        }
    );
}

#[tokio::test]
async fn the_load_averages_name_an_unreadable_loadavg() {
    let dir = tempfile::tempdir().expect("temp dir");
    let error = load_facts(dir.path()).await.expect_err("loadavg is missing");
    assert!(error.contains("loadavg"), "the reason names the file: {error}");
}

#[tokio::test]
async fn the_memory_facts_come_from_meminfo() {
    let dir = tempfile::tempdir().expect("temp dir");
    write(
        dir.path(),
        "meminfo",
        "MemTotal:        65720320 kB\nMemAvailable:    22385000 kB\nSwapTotal:         4194304 kB\nSwapFree:          4194304 kB\n",
    );
    let gib = 1024.0 * 1024.0 * 1024.0;
    assert_eq!(
        memory_facts(dir.path()).await.expect("the memory facts are read"),
        MemoryFacts {
            used_gib: (65_720_320.0 - 22_385_000.0) * 1024.0 / gib,
            total_gib: 65_720_320.0 * 1024.0 / gib,
            available_gib: 22_385_000.0 * 1024.0 / gib,
            swap_used_gib: 0.0,
            swap_total_gib: 4.0,
        }
    );
}

#[tokio::test]
async fn the_swap_facts_stay_empty_without_swap_in_meminfo() {
    let dir = tempfile::tempdir().expect("temp dir");
    write(
        dir.path(),
        "meminfo",
        "MemTotal:        65720320 kB\nMemAvailable:    22385000 kB\n",
    );
    let facts = memory_facts(dir.path()).await.expect("the memory facts are read");
    assert_eq!(facts.swap_used_gib, 0.0);
    assert_eq!(facts.swap_total_gib, 0.0);
}

#[tokio::test]
async fn the_disk_facts_come_from_the_statvfs_provider() {
    let home = tempfile::tempdir().expect("temp dir");
    let statvfs: Arc<dyn StatvfsProvider> = Arc::new(|_: &Path| {
        Ok(StatvfsStats {
            fragment_size: 4096,
            block_size: 4096,
            total_blocks: 250_000_000,
            available_blocks: 125_000_000,
            total_inodes: 1,
            available_inodes: 1,
        })
    });
    let gib = 1024.0 * 1024.0 * 1024.0;
    let free = 125_000_000.0 * 4096.0 / gib;
    let size = 250_000_000.0 * 4096.0 / gib;
    assert_eq!(
        disk_facts(home.path(), statvfs).await.expect("the disk facts are read"),
        DiskFacts {
            free_gib: free,
            size_gib: size,
            used_percent: 50.0
        }
    );
}

#[tokio::test]
async fn a_failed_statvfs_names_the_filesystem_of_the_home() {
    let home = tempfile::tempdir().expect("temp dir");
    let statvfs: Arc<dyn StatvfsProvider> = Arc::new(|_: &Path| Err(rustix::io::Errno::NOENT));
    let error = disk_facts(home.path(), statvfs)
        .await
        .expect_err("the filesystem is unreadable");
    assert!(error.contains("statvfs"), "the reason names the source: {error}");
}

#[tokio::test]
async fn a_failed_statvfs_reason_names_no_path() {
    let home = tempfile::tempdir().expect("temp dir");
    let statvfs: Arc<dyn StatvfsProvider> = Arc::new(|_: &Path| Err(rustix::io::Errno::NOENT));
    let error = disk_facts(home.path(), statvfs)
        .await
        .expect_err("the filesystem is unreadable");
    assert!(
        !error.contains(&home.path().to_string_lossy().into_owned()),
        "the reason carries no path: {error}"
    );
    assert!(error.contains("AGENTS_HOME"), "the reason names the home: {error}");
}

#[tokio::test]
async fn a_zero_block_size_reason_names_no_path() {
    let home = tempfile::tempdir().expect("temp dir");
    let statvfs: Arc<dyn StatvfsProvider> = Arc::new(|_: &Path| {
        Ok(StatvfsStats {
            fragment_size: 0,
            block_size: 0,
            total_blocks: 10,
            available_blocks: 5,
            total_inodes: 1,
            available_inodes: 1,
        })
    });
    let error = disk_facts(home.path(), statvfs)
        .await
        .expect_err("the filesystem is unreadable");
    assert!(
        !error.contains(&home.path().to_string_lossy().into_owned()),
        "the reason carries no path: {error}"
    );
    assert!(error.contains("AGENTS_HOME"), "the reason names the home: {error}");
}

#[tokio::test]
async fn the_cpu_split_counts_steal_as_work() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stat = dir.path().join("stat");
    write(dir.path(), "stat", "cpu  0 0 0 0 0 0 0 0 0 0\nprocs_blocked 0\n");
    // The window is 0, so the wait is the only place where the fake's cpu line can change between the reads.
    // `steal` (the 8th cpu field) grows by 400: busy is user 100 + steal 400 of the 1000 ticks.
    let rewrite = move |_: Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::write(
                stat,
                "cpu  100 0 0 500 0 0 0 400 0 0\nprocs_running 5\nprocs_blocked 2\n",
            )
            .expect("the second stat is written");
        })
    };
    let facts = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        Duration::ZERO,
        rewrite,
    )
    .await
    .cpu
    .expect("the cpu facts are read");
    assert_eq!(facts.busy_percent, 50.0, "{facts:?}");
    assert_eq!(facts.idle_percent, 50.0);
    assert_eq!(facts.wait_percent, 0.0);
    assert_eq!(facts.blocked, 2);
}

#[test]
fn a_unit_never_active_prints_since_dash() {
    let line =
        into_lines("u.service", "ActiveState=inactive\nActiveEnterTimestamp=\n").expect("the unit's line is filled in");
    assert_eq!(line, "u.service inactive since -");
}

/// The kernel writes the io fields with a colon, and the stat of the fake process carries its tail
/// through `starttime`: the zero ticks the tests reuse stand for the same started moment at both ends.
const STAT_TAIL: &str = " 0 0 0 0 0 0 0";

/// Writes the procfs files of one process under `root/<pid>/`: its `comm`, `stat`, `io` and, when given,
/// its `cmdline`. The `cwd` target is written only when a test wants one; the reader takes `utime` and
/// `stime` from the two fields after `majflt cmajflt`, and the fake's `starttime` is 0.
fn write_pid(root: &Path, pid: u32, comm: &str, utime: u64, stime: u64, write_bytes: u64, cmdline: Option<&str>) {
    let dir = root.join(pid.to_string());
    std::fs::create_dir_all(&dir).expect("the process directory is made");
    std::fs::write(dir.join("comm"), format!("{comm}\n")).expect("comm is written");
    std::fs::write(
        dir.join("stat"),
        format!("{pid} ({comm}) R 1 1 1 1 1 0 1 1 1 1 {utime} {stime}{STAT_TAIL}\n"),
    )
    .expect("stat is written");
    std::fs::write(
        dir.join("io"),
        format!("rchar: 0\nwchar: 0\nsyscr: 0\nsyscw: 0\nread_bytes: 0\nwrite_bytes: {write_bytes}\n"),
    )
    .expect("io is written");
    if let Some(cmdline) = cmdline {
        // The file's arguments are separated by NULs, as the kernel writes them.
        std::fs::write(dir.join("cmdline"), cmdline.replace(' ', "\u{0}") + "\u{0}").expect("cmdline is written");
    }
}

/// Writes the second `stat` of a process, as a same-shaped kernel line: the utime and stime given,
/// with the `starttime` ticks of the moment the fake process started at.
fn write_second_stat(root: &Path, pid: u32, comm: &str, utime: u64, stime: u64, start: u64) {
    std::fs::write(
        root.join(pid.to_string()).join("stat"),
        format!("{pid} ({comm}) R 1 1 1 1 1 0 1 1 1 1 {utime} {stime} 0 0 0 0 0 0 {start}\n"),
    )
    .expect("the second stat is written");
}

/// The window of the process tests: whole seconds, so the percentages are plain divisions.
const ONE_SECOND: std::time::Duration = std::time::Duration::from_secs(1);

/// The clock ticks per second the tests assume: 100, like the common live value.
fn test_ticks() -> std::num::NonZeroU64 {
    std::num::NonZeroU64::new(100).expect("100 ticks is not zero")
}

/// The owner of the fake procfs's pid directories: the uid of the test's own temporary root, whose
/// dirs are made by this run's user.
fn test_uid(dir: &Path) -> u32 {
    std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(dir).expect("the temp root's metadata"))
}

#[tokio::test]
async fn the_top_cpu_processes_are_the_five_with_the_most_ticks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    // Seven processes of one whole CPU count: each works pid×100 ticks over the second.
    for pid in [1, 2, 3, 4, 5, 6, 7] {
        write_pid(dir.path(), pid, "proc", 0, 0, 0, None);
    }
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            for pid in [1, 2, 3, 4, 5, 6, 7] {
                let ticks = pid * 100;
                std::fs::write(
                    root.join(pid.to_string()).join("stat"),
                    format!("{pid} (proc) R 1 1 1 1 1 0 1 1 1 1 {ticks} 0 0 0 0 0 0 0 0\n"),
                )
                .expect("the second stat is written");
            }
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top,
        TopProcesses {
            cpu: vec![
                TopCpuProcess {
                    comm: "proc".into(),
                    cpu_percent: 700.0,
                    task: None
                },
                TopCpuProcess {
                    comm: "proc".into(),
                    cpu_percent: 600.0,
                    task: None
                },
                TopCpuProcess {
                    comm: "proc".into(),
                    cpu_percent: 500.0,
                    task: None
                },
                TopCpuProcess {
                    comm: "proc".into(),
                    cpu_percent: 400.0,
                    task: None
                },
                TopCpuProcess {
                    comm: "proc".into(),
                    cpu_percent: 300.0,
                    task: None
                },
            ],
            disk: vec![],
            unreadable: 0,
        }
    );
}

#[tokio::test]
async fn the_top_writers_come_from_write_bytes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    // Two tie by pid (12 before 24), one is a fast writer of exactly 12.345 MB/s.
    write_pid(dir.path(), 24, "twice", 0, 0, 9_000_000, None);
    write_pid(dir.path(), 12, "once", 0, 0, 9_000_000, None);
    write_pid(dir.path(), 50, "fast", 0, 0, 8_000_000, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::write(root.join("24").join("io"), "write_bytes: 10000000\n").expect("the second io is written");
            std::fs::write(root.join("12").join("io"), "write_bytes: 10000000\n").expect("the second io is written");
            std::fs::write(root.join("50").join("io"), "write_bytes: 20345000\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the write rates are read");
    assert_eq!(
        top.disk,
        vec![
            TopDiskProcess {
                comm: "fast".into(),
                mb_written: 12.345,
                task: None
            },
            TopDiskProcess {
                comm: "once".into(),
                mb_written: 1.0,
                task: None
            },
            TopDiskProcess {
                comm: "twice".into(),
                mb_written: 1.0,
                task: None
            },
        ]
    );
    assert_eq!(top.cpu, vec![]);
    assert_eq!(top.unreadable, 0);
}

#[tokio::test]
async fn a_task_id_is_taken_from_the_command_line_and_nothing_else() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(
        dir.path(),
        9,
        "cargo",
        0,
        0,
        0,
        Some("/usr/bin/cargo test --x /home/u/agents/tasks/task-20270101-010203-ab12/x SECRET=1"),
    );
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            write_second_stat(&root, 9, "cargo", 4, 1, 0);
            std::fs::write(root.join("9").join("io"), "write_bytes: 5000000\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![TopCpuProcess {
            comm: "cargo".into(),
            cpu_percent: 5.0,
            task: Some("task-20270101-010203-ab12".into()),
        }]
    );
    // Nothing else of the command line is kept: the text of the section names the program and the task only.
    let report = agent_core::hostctl::host_report(&agent_core::hostctl::HostFacts {
        load: Ok(agent_core::hostctl::LoadFacts {
            one: 0.0,
            five: 0.0,
            fifteen: 0.0,
            cpus: 1,
        }),
        cpu: Ok(CpuFacts {
            busy_percent: 0.0,
            idle_percent: 100.0,
            wait_percent: 0.0,
            blocked: 0,
            sample_seconds: 1,
        }),
        memory: Ok(MemoryFacts {
            used_gib: 0.0,
            total_gib: 1.0,
            available_gib: 1.0,
            swap_used_gib: 0.0,
            swap_total_gib: 0.0,
        }),
        disk: Ok(DiskFacts {
            free_gib: 1.0,
            size_gib: 1.0,
            used_percent: 0.0,
        }),
        services: Ok(vec![]),
        top: Ok(top),
    });
    assert!(!report.contains("/home/u"), "no home path in the report: {report}");
    assert!(
        !report.contains("SECRET"),
        "no command line detail in the report: {report}"
    );
}

#[tokio::test]
async fn a_task_id_may_come_from_the_working_directory_when_the_command_line_has_none() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 8, "writer", 0, 0, 0, None);
    // The reader looks in /proc/<pid>/cwd, which is a symlink; the fake procfs holds the same symlink,
    // so `read_link` answers with the working directory of the process.
    // The target of the symlink is relative on purpose: `read_link` answers with the symlink's raw
    // text, so the task id comes from the fake's own directory, never from this run's temp dir.
    let workdir = dir.path().join("tasks/task-20270101-010203-ab12/work");
    std::fs::create_dir_all(&workdir).expect("the task's work directory is made");
    let target = std::path::Path::new("tasks/task-20270101-010203-ab12/work");
    std::os::unix::fs::symlink(target, dir.path().join("8").join("cwd")).expect("cwd is the task's directory");
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            write_second_stat(&root, 8, "writer", 500, 0, 0);
            std::fs::write(root.join("8").join("io"), "write_bytes: 0\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![TopCpuProcess {
            comm: "writer".into(),
            cpu_percent: 500.0,
            task: Some("task-20270101-010203-ab12".into()),
        }]
    );
}

#[tokio::test]
async fn a_process_that_ends_in_the_window_is_left_out() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 40, "short", 0, 0, 0, None);
    write_pid(dir.path(), 41, "long", 0, 0, 0, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::remove_dir_all(root.join("40")).expect("a process that ended; the files are gone");
            write_second_stat(&root, 41, "long", 100, 0, 0);
            std::fs::write(root.join("41").join("io"), "write_bytes: 0\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top,
        TopProcesses {
            cpu: vec![TopCpuProcess {
                comm: "long".into(),
                cpu_percent: 100.0,
                task: None
            }],
            disk: vec![],
            unreadable: 0,
        }
    );
}

#[tokio::test]
async fn an_unreadable_process_is_counted_and_skipped() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 50, "opaque", 0, 0, 0, None);
    write_pid(dir.path(), 51, "clear", 0, 0, 0, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::remove_file(root.join("50").join("comm")).expect("the comm is unreadable now");
            write_second_stat(&root, 51, "clear", 100, 0, 0);
            std::fs::write(root.join("51").join("io"), "write_bytes: 0\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![TopCpuProcess {
            comm: "clear".into(),
            cpu_percent: 100.0,
            task: None
        }]
    );
    assert_eq!(top.disk, vec![]);
    assert_eq!(top.unreadable, 1);
}

#[tokio::test]
async fn the_cpu_and_the_processes_take_their_reads_around_one_wait() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 13, "worker", 0, 0, 0, None);
    // The rewrite in the wait moves both the cpu line of `stat` and the process's counters at once,
    // so both sections come out of the one window the `wait` marks.
    write(dir.path(), "stat", "cpu  0 0 0 0 0 0 0 0 0 0\nprocs_blocked 0\n");
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::write(root.join("stat"), "cpu  100 0 0 900 0 0 0 0 0 0\nprocs_blocked 1\n")
                .expect("the second stat is written");
            write_second_stat(&root, 13, "worker", 400, 0, 0);
            std::fs::write(root.join("13").join("io"), "write_bytes: 1500000\n").expect("the second io is written");
        })
    };
    let waits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sample = sample_window(dir.path(), Some(test_ticks()), test_uid(dir.path()), ONE_SECOND, {
        let waits = std::sync::Arc::clone(&waits);
        move |window| {
            waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let rewrite = rewrite;
            Box::pin(async move { rewrite(window).await })
        }
    })
    .await;
    let cpu = sample.cpu.expect("the cpu facts are read");
    assert_eq!(cpu.busy_percent, 10.0, "{cpu:?}");
    assert_eq!(cpu.wait_percent, 0.0);
    let top = sample.top.expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![TopCpuProcess {
            comm: "worker".into(),
            cpu_percent: 400.0,
            task: None
        }]
    );
    assert_eq!(top.disk.len(), 1, "{top:?}");
    assert_eq!(waits.load(std::sync::atomic::Ordering::SeqCst), 1, "one wait for both");
}

#[tokio::test]
async fn a_stat_whose_comm_holds_a_paren_and_a_space_is_split_at_the_last_paren() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    // The comm itself holds `) `: only the *last* closing parenthesis ends it.
    write_pid(dir.path(), 60, "a) b", 0, 0, 0, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            write_second_stat(&root, 60, "a) b", 400, 100, 0);
            std::fs::write(root.join("60").join("io"), "write_bytes: 0\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![TopCpuProcess {
            comm: "a) b".into(),
            cpu_percent: 500.0,
            task: None
        }]
    );
    assert_eq!(top.unreadable, 0);
}

#[tokio::test]
async fn a_pid_reused_inside_the_window_is_left_out() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 9, "first", 0, 0, 0, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            // The same pid with a new starttime: a different process, never the one of the first scan.
            write_second_stat(&root, 9, "second", 400, 100, 20);
            std::fs::write(root.join("9").join("io"), "write_bytes: 2500000\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![],
        "a replacement process is not the first scan's: {top:?}"
    );
    assert_eq!(top.disk, vec![]);
    assert_eq!(top.unreadable, 0);
}

#[tokio::test]
async fn a_task_id_survives_a_command_line_that_is_not_utf8() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 9, "cargo", 0, 0, 0, None);
    // One argument is not text; the task id after it must still be found in the raw bytes.
    let raw: &[u8] = b"/usr/bin/cargo\0\xff\0task-20270101-010203-ab12\0";
    std::fs::write(dir.path().join("9").join("cmdline"), raw).expect("the raw cmdline is written");
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            write_second_stat(&root, 9, "cargo", 100, 0, 0);
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(
        top.cpu,
        vec![TopCpuProcess {
            comm: "cargo".into(),
            cpu_percent: 100.0,
            task: Some("task-20270101-010203-ab12".into()),
        }]
    );
}

#[tokio::test]
async fn a_process_that_appears_in_the_window_is_left_out() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    write_pid(dir.path(), 70, "old", 0, 0, 0, None);
    write_pid(dir.path(), 72, "held", 0, 0, 0, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            // A pid the first scan never saw: it carries no comparable pair. One process of the
            // first scan stays whole, so that only the new one is judged by its absence.
            let new_dir = root.join("71");
            std::fs::create_dir_all(&new_dir).expect("the new process directory is made");
            std::fs::write(new_dir.join("comm"), "new\n").expect("comm is written");
            std::fs::write(
                new_dir.join("stat"),
                "71 (new) R 1 1 1 1 1 0 1 1 1 1 900 0 0 0 0 0 0 0 400\n",
            )
            .expect("stat is written");
            std::fs::write(new_dir.join("io"), "write_bytes: 7000000\n").expect("io is written");
            write_second_stat(&root, 72, "held", 300, 0, 0);
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    let names: Vec<String> = top.cpu.iter().map(|process| process.comm.clone()).collect();
    assert_eq!(
        names,
        vec!["held".to_owned()],
        "the process that appeared inside the window is left out: {top:?}"
    );
    assert_eq!(top.disk, vec![]);
    assert_eq!(top.unreadable, 0);
}

#[tokio::test]
async fn a_counter_that_went_backwards_is_skipped_and_counted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    // The second reading stands below the first, which no live process's counter does.
    write_pid(dir.path(), 44, "rewound", 100, 0, 0, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            write_second_stat(&root, 44, "rewound", 50, 0, 0);
            std::fs::write(root.join("44").join("io"), "write_bytes: 5000000\n").expect("the second io is written");
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(top.cpu, vec![], "a backwards work counter carries no comparable pair");
    assert_eq!(top.disk, vec![]);
    assert_eq!(top.unreadable, 1);
}

#[tokio::test]
async fn processes_with_equal_ticks_are_ranked_by_the_ascending_pid() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().to_path_buf();
    // Seven processes of one whole CPU count each, all with the same ticks, one name of its own.
    // The names differ so that a stable-by-name or reversed order is caught, and the fifth place is
    // a tie with the sixth, which the truncation of the top five must settle by pid.
    for (letter, pid) in [
        ('a', 11),
        ('b', 12),
        ('c', 13),
        ('d', 14),
        ('e', 15),
        ('f', 16),
        ('g', 17),
    ] {
        write_pid(dir.path(), pid, &letter.to_string(), 0, 0, 0, None);
    }
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            for (letter, pid) in [
                ('a', 11),
                ('b', 12),
                ('c', 13),
                ('d', 14),
                ('e', 15),
                ('f', 16),
                ('g', 17),
            ] {
                write_second_stat(&root, pid, &letter.to_string(), 100, 0, 0);
                std::fs::write(root.join(pid.to_string()).join("io"), "write_bytes: 0\n")
                    .expect("the second io is written");
            }
        })
    };
    let top = sample_window(
        dir.path(),
        Some(test_ticks()),
        test_uid(dir.path()),
        ONE_SECOND,
        rewrite,
    )
    .await
    .top
    .expect("the process facts are read");
    let names: Vec<String> = top.cpu.iter().map(|process| process.comm.clone()).collect();
    assert_eq!(
        names,
        vec![
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
            "d".to_owned(),
            "e".to_owned()
        ],
        "ties are by the ascending pid, and only the five smallest pids stay: {names:?}"
    );
    for process in &top.cpu {
        assert_eq!(process.cpu_percent, 100.0, "{top:?}");
    }
}

#[tokio::test]
async fn a_process_of_another_user_is_neither_ranked_nor_counted() {
    let dir = tempfile::tempdir().expect("temp dir");
    write_pid(dir.path(), 81, "mine", 0, 0, 0, None);
    write_pid(dir.path(), 82, "theirs", 0, 0, 0, None);
    // The two readings of the sampler write new ticks, each call of its own amount, so the two
    // windows each see a growing counter.
    let second_reading =
        |root: std::path::PathBuf, ticks: u64| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
            Box::pin(async move {
                write_second_stat(&root, 81, "mine", ticks, 0, 0);
                write_second_stat(&root, 82, "theirs", ticks, 0, 0);
            })
        };
    // A uid of its own: the fake's pid dirs belong to the test's user, so the other one owns nothing
    // of the fake, and the sampler counts and ranks nothing of it.
    let stranger = test_uid(dir.path()).wrapping_add(1);
    let top = sample_window(dir.path(), Some(test_ticks()), stranger, ONE_SECOND, {
        let root = dir.path().to_path_buf();
        move |_: std::time::Duration| second_reading(root, 100)
    })
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(top.cpu, vec![]);
    assert_eq!(top.disk, vec![]);
    assert_eq!(
        top.unreadable, 0,
        "another user's unreadable process is not ours to count"
    );
    let top = sample_window(dir.path(), Some(test_ticks()), test_uid(dir.path()), ONE_SECOND, {
        let root = dir.path().to_path_buf();
        move |_: std::time::Duration| second_reading(root, 300)
    })
    .await
    .top
    .expect("the process facts are read");
    assert_eq!(top.unreadable, 0, "our own processes are readable");
    assert_eq!(top.cpu.len(), 2, "{top:?}");
}

/// Writes a sparse file of `bytes` at `path`: its length is `bytes`, but no disk blocks are used.
fn write_sparse(path: &Path, bytes: u64) {
    let file = std::fs::File::create(path).expect("the sparse file is created");
    file.set_len(bytes).expect("the sparse file takes its length");
}

#[tokio::test]
async fn the_test_lock_names_its_label_task_and_age() {
    let dir = tempfile::tempdir().expect("temp dir");
    let lock = dir.path().join("lock");
    std::fs::write(
        &lock,
        "label=rust-tests\ndir=/home/u/x/task-20261231-120000-abcd/22/verify\npid=42\npgid=42\n",
    )
    .expect("the fake lock is written");
    // The lock was taken seven minutes ago: its age comes from the file's mtime.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&lock)
        .expect("the lock is opened")
        .set_modified(SystemTime::now() - Duration::from_mins(7))
        .expect("the mtime is set");
    let facts = test_lock_facts(&lock).await.expect("the lock is read");
    let holder = facts.holder.as_ref().expect("a holder");
    assert_eq!(holder.label, "rust-tests");
    assert_eq!(holder.task.as_deref(), Some("task-20261231-120000-abcd"));
    assert_eq!(holder.minutes, 7);

    // The section names the label, the task and the age, and no path of the holder's directory.
    let report = agent_core::hostctl::host_report_with(&every_section_unreadable(), &install(facts.clone()));
    assert!(
        report.contains("test lock: held by rust-tests task task-20261231-120000-abcd for 7 min"),
        "{report}"
    );
    assert!(
        !report.contains("/home/u"),
        "the holder's path never reaches the report: {report}"
    );
}

#[tokio::test]
async fn a_missing_lock_is_free() {
    let dir = tempfile::tempdir().expect("temp dir");
    let facts = test_lock_facts(&dir.path().join("no-lock-here"))
        .await
        .expect("a free lock is read");
    assert_eq!(facts, TestLockFacts { holder: None });
    let report = agent_core::hostctl::host_report_with(&every_section_unreadable(), &install(facts));
    assert!(report.contains("test lock: free"), "{report}");
}

#[tokio::test]
async fn an_oversized_lock_is_not_readable() {
    let dir = tempfile::tempdir().expect("temp dir");
    let lock = dir.path().join("lock");
    // A lock larger than the reader's bound cannot be shown: its holder is unknown, and the section
    // says so instead of pretending the lock is free.
    std::fs::write(&lock, "x".repeat(5_000)).expect("the oversized lock is written");
    let error = test_lock_facts(&lock)
        .await
        .expect_err("the lock is larger than the bound");
    assert!(error.contains("larger than"), "the reason says what is wrong: {error}");

    let install = agent_core::hostctl::HostInstallFacts {
        live: Ok(agent_core::hostctl::LiveFacts {
            running: Err("unreadable".into()),
            origin: None,
        }),
        test_lock: Err(error),
        sizes: Ok(agent_core::hostctl::SizesFacts {
            verify: agent_core::hostctl::SizeFacts {
                gib: 0.0,
                complete: true,
            },
            history: agent_core::hostctl::SizeFacts {
                gib: 0.0,
                complete: true,
            },
            measured_minutes: 0,
        }),
    };
    let report = agent_core::hostctl::host_report_with(&every_section_unreadable(), &install);
    assert!(
        report.contains("test lock: not readable"),
        "an unreadable lock is named, not free: {report}"
    );
    assert!(
        !report.contains(lock.to_string_lossy().as_ref()),
        "the lock's path never reaches the report: {report}"
    );
}

#[tokio::test]
async fn a_lock_without_a_label_shows_unknown() {
    let dir = tempfile::tempdir().expect("temp dir");
    let lock = dir.path().join("lock");
    std::fs::write(&lock, "dir=/home/u/x/task-20261231-120000-abcd/22/verify\npid=42\n")
        .expect("the fake lock is written");
    let facts = test_lock_facts(&lock).await.expect("the lock is read");
    let holder = facts.holder.as_ref().expect("a holder");
    assert_eq!(holder.label, "unknown");
    assert_eq!(holder.task.as_deref(), Some("task-20261231-120000-abcd"));
}

#[test]
fn a_long_label_is_bounded() {
    let long = "y".repeat(200);
    let text = format!("label={long}\ndir=/x\n");
    let holder = super::lock_holder(&text, Some(0)).expect("the lock text is read");
    assert_eq!(
        holder.label.chars().count(),
        64,
        "the label is bounded: {}",
        holder.label
    );
    assert!(
        !holder.label.contains(&long),
        "the whole label never reaches the report: {}",
        holder.label
    );
}

#[test]
fn a_label_of_odd_characters_keeps_only_printable_ones() {
    let holder = super::lock_holder("label=ok\u{7}bad\ndir=/x\n", Some(0)).expect("the lock text is read");
    assert_eq!(holder.label, "okbad");
}

#[test]
fn a_lock_of_only_odd_label_characters_shows_unknown() {
    let holder = super::lock_holder("label=\u{7}\u{1b}\ndir=/x\n", Some(0)).expect("the lock text is read");
    assert_eq!(holder.label, "unknown");
}

#[test]
fn a_lock_without_a_readable_age_is_not_readable() {
    let error = super::lock_holder("label=x\n", None).expect_err("the age of the lock is unknown");
    assert!(error.contains("modification time"), "{error}");
}

#[test]
fn task_ids_are_read_only_in_the_exact_shape() {
    let cases = [
        ("task-20261231-120000-abcd", Some("task-20261231-120000-abcd")),
        (
            "/home/u/x/task-20261231-120000-abcd/22/verify",
            Some("task-20261231-120000-abcd"),
        ),
        ("task-20261231-120000-ABCD", None),
        ("task-2026123-120000-abcd", None),
        ("task-20261231-12000-abcd", None),
        ("task-20261231_120000-abcd", None),
        ("/home/u/x/build/22", None),
    ];
    for (text, expected) in cases {
        assert_eq!(super::task_id(text).as_deref(), expected, "{text}");
    }
}

#[tokio::test]
async fn a_lock_of_exactly_the_bound_is_read() {
    let dir = tempfile::tempdir().expect("temp dir");
    let lock = dir.path().join("lock");
    let head = "label=x\n";
    // Exactly the reader's 4 KiB bound is still read; one byte more is refused.
    std::fs::write(&lock, format!("{head}{}", "y".repeat(4096 - head.len()))).expect("the lock is written");
    let facts = test_lock_facts(&lock).await.expect("a lock of the bound is read");
    assert!(facts.holder.is_some());

    std::fs::write(&lock, format!("{head}{}", "y".repeat(4097 - head.len()))).expect("the lock is written");
    let error = test_lock_facts(&lock)
        .await
        .expect_err("a lock one byte over the bound is refused");
    assert!(error.contains("larger than"), "{error}");
}

#[tokio::test]
async fn a_lock_that_is_not_text_is_not_readable() {
    let dir = tempfile::tempdir().expect("temp dir");
    let lock = dir.path().join("lock");
    std::fs::write(&lock, b"label=\xff\xfe\n").expect("the lock is written");
    let error = test_lock_facts(&lock)
        .await
        .expect_err("bytes that are not text are refused");
    assert!(error.contains("not text"), "{error}");
}

#[tokio::test]
async fn sizes_are_measured_once_in_ten_minutes() {
    let home = tempfile::tempdir().expect("temp dir");
    let verify = home.path().join("verify");
    std::fs::create_dir_all(&verify).expect("the verify directory is made");
    write_sparse(&verify.join("a"), 1 << 30);
    write_sparse(&home.path().join("history.db"), 1 << 29);

    let cache = SizesCache::new();
    let first = cache
        .sizes(Instant::now(), home.path())
        .await
        .expect("the sizes are read");
    assert_eq!(first.verify.gib, 1.0, "the verify directory is one GiB");
    assert_eq!(first.history.gib, 0.5, "the history is half a GiB");
    assert_eq!(first.measured_minutes, 0);

    // A new GiB appears, but the measurement is younger than the window: it is not walked again.
    write_sparse(&verify.join("b"), 1 << 30);
    let second = cache
        .sizes(Instant::now() + Duration::from_mins(1), home.path())
        .await
        .expect("the sizes are reused");
    assert_eq!(second.verify.gib, 1.0, "the walk is not repeated within the window");
    assert_eq!(second.measured_minutes, 1);

    // Past the window the walk runs again and keeps the newer measurement.
    let third = cache
        .sizes(Instant::now() + SIZES_REMEASURE + Duration::from_mins(1), home.path())
        .await
        .expect("the sizes are read again");
    assert_eq!(third.verify.gib, 2.0, "the walk sees the second GiB");
    assert_eq!(third.measured_minutes, 0);
}

/// Every section of the base report unreadable, so a test reads only the install sections.
fn every_section_unreadable() -> agent_core::hostctl::HostFacts {
    agent_core::hostctl::HostFacts {
        load: Err("unreadable".into()),
        cpu: Err("unreadable".into()),
        memory: Err("unreadable".into()),
        disk: Err("unreadable".into()),
        services: Err("unreadable".into()),
        top: Err("unreadable".into()),
    }
}

/// The install facts of a test that checks only the `test lock` section.
fn install(test_lock: TestLockFacts) -> agent_core::hostctl::HostInstallFacts {
    agent_core::hostctl::HostInstallFacts {
        live: Ok(agent_core::hostctl::LiveFacts {
            running: Ok("main-abc1234".into()),
            origin: None,
        }),
        test_lock: Ok(test_lock),
        sizes: Ok(agent_core::hostctl::SizesFacts {
            verify: agent_core::hostctl::SizeFacts {
                gib: 0.0,
                complete: true,
            },
            history: agent_core::hostctl::SizeFacts {
                gib: 0.0,
                complete: true,
            },
            measured_minutes: 0,
        }),
    }
}

/// A helper that prints far more than the cap keeps on its standard output comes back as the cap's
/// reason, not whole: a surprising writer must not fill the report's memory with its output.
#[tokio::test]
async fn a_helper_that_prints_over_the_cap_is_rejected() {
    // 256 KiB, well over the helper's bound.
    let script = "dd if=/dev/zero bs=1024 count=256 2>/dev/null | tr '\\0' 'a'";
    let reason = run_bounded("sh", &["-c", script], 10)
        .await
        .expect_err("output past the helper's byte cap must be rejected, not returned whole");
    assert_eq!(
        reason, "sh printed more than 65536 bytes",
        "the reason must name the helper and the cap it passed, not some other failure"
    );
}

/// A helper that overflows its standard error while exiting zero is rejected the same way: the cap
/// covers both streams, so a quiet stdout is not a way past it.
#[tokio::test]
async fn a_helper_that_overflows_stderr_is_rejected() {
    // 256 KiB to stderr, nothing to stdout, exit zero.
    let script = "dd if=/dev/zero bs=1024 count=256 2>/dev/null | tr '\\0' 'a' 1>&2";
    let reason = run_bounded("sh", &["-c", script], 10)
        .await
        .expect_err("output past the helper's byte cap on stderr must be rejected too");
    assert_eq!(
        reason, "sh printed more than 65536 bytes",
        "the reason must name the helper and the cap it passed, not some other failure"
    );
}

/// A helper that runs past its bound is killed with its whole process group: a descendant it started
/// behind itself is killed with it, not left running past its leader.
#[tokio::test]
async fn a_helper_over_its_bound_is_killed_with_its_process_group() {
    let dir = tempfile::tempdir().expect("temp dir");
    let pidfile = dir.path().join("descendant.pid");
    // The descendant records its own pid at once and then sleeps far past the leader's bound and far
    // past the wait below: a kill of the leader alone leaves it running, so its pid is the evidence
    // this test watches.
    let script = format!("sleep 120 & printf '%s' \"$!\" > '{}'; sleep 120", pidfile.display());
    let reason = run_bounded("sh", &["-c", script.as_str()], 1)
        .await
        .expect_err("a helper past its bound must come back as its reason");
    assert_eq!(reason, "sh took more than 1 seconds");
    let pid = read_pid(&pidfile);
    // Wait for the descendant to end — gone, or a zombie until its killed parent is reaped — instead
    // of for a fixed time: one that survived sleeps far past this wait and never ends within it.
    assert!(
        wait_until_ended(pid, Duration::from_secs(20)),
        "the descendant {pid} of a timed-out helper must be killed with its whole group"
    );
}

/// The pid a helper wrote to `path`. The helper writes it at once, but the file may lag on a loaded
/// host, so the read is retried with a bound.
fn read_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "the helper wrote no pid to {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `pid` is still running: `/proc/<pid>` exists and its state is neither `Z` (it ended and
/// waits to be reaped) nor absent.
fn is_running(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .and_then(|state| state.chars().next())
            .is_some_and(|state| state != 'Z'),
        Err(_) => false,
    }
}

/// Waits, bounded by `patience`, for `pid` to stop running: the descendant of a killed group ends at
/// once, while one that survived keeps the whole `sleep` it was given.
fn wait_until_ended(pid: u32, patience: Duration) -> bool {
    let deadline = Instant::now() + patience;
    loop {
        if !is_running(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
