//! Unit tests of the host facts readers, against a fake procfs and a fake statvfs provider.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_core::hostctl::{CpuFacts, DiskFacts, LoadFacts, MemoryFacts, TopCpuProcess, TopDiskProcess, TopProcesses};

use crate::debug::machine::{StatvfsProvider, StatvfsStats};

use super::into_lines;
use super::{disk_facts, load_facts, memory_facts, sample_window};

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
