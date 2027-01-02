//! Unit tests of the host facts readers, against a fake procfs and a fake statvfs provider.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_core::hostctl::{CpuFacts, DiskFacts, LoadFacts, MemoryFacts, TopCpuProcess, TopDiskProcess, TopProcesses};

use crate::debug::machine::{StatvfsProvider, StatvfsStats};

use super::into_lines;
use super::{cpu_split, disk_facts, load_facts, memory_facts, top_processes};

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
    let facts = cpu_split(dir.path(), Duration::ZERO, rewrite)
        .await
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
    let facts = cpu_split(dir.path(), Duration::ZERO, rewrite)
        .await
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

/// Writes the procfs files of one process under `root/<pid>/`: its `comm`, `stat`, `io` and, when given,
/// its `cmdline`. The `cwd` target is written only when a test wants one; the reader takes `utime` and
/// `stime` from the two fields after `majflt cmajflt`.
fn write_pid(root: &Path, pid: u32, comm: &str, utime: u64, stime: u64, write_bytes: u64, cmdline: Option<&str>) {
    let dir = root.join(pid.to_string());
    std::fs::create_dir_all(&dir).expect("the process directory is made");
    std::fs::write(dir.join("comm"), format!("{comm}\n")).expect("comm is written");
    std::fs::write(
        dir.join("stat"),
        format!("{pid} ({comm}) R 1 1 1 1 1 0 1 1 1 1 {utime} {stime}\n"),
    )
    .expect("stat is written");
    std::fs::write(
        dir.join("io"),
        format!("rchar 0\nwchar 0\nsyscr 0\nsyscw 0\nread_bytes 0\nwrite_bytes {write_bytes}\n"),
    )
    .expect("io is written");
    if let Some(cmdline) = cmdline {
        // The file's arguments are separated by NULs, as the kernel writes them.
        std::fs::write(dir.join("cmdline"), cmdline.replace(' ', "\u{0}") + "\u{0}").expect("cmdline is written");
    }
}

/// The window of the process tests: whole seconds, so the percentages are plain divisions.
const ONE_SECOND: std::time::Duration = std::time::Duration::from_secs(1);

/// The clock ticks per second the tests assume: 100, like the common live value.
fn test_ticks() -> std::num::NonZeroU64 {
    std::num::NonZeroU64::new(100).expect("100 ticks is not zero")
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
                std::fs::write(
                    root.join(pid.to_string()).join("stat"),
                    format!("{pid} (proc) R 1 1 1 1 1 0 1 1 1 1 {} 0\n", pid * 100),
                )
                .expect("the second stat is written");
            }
        })
    };
    let top = top_processes(dir.path(), test_ticks(), ONE_SECOND, rewrite)
        .await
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
    // Two tie by pid (24 before 12), one is a fast writer of exactly 12.345 MB/s.
    write_pid(dir.path(), 24, "twice", 0, 0, 9_000_000, None);
    write_pid(dir.path(), 12, "once", 0, 0, 9_000_000, None);
    write_pid(dir.path(), 50, "fast", 0, 0, 8_000_000, None);
    let rewrite = move |_: std::time::Duration| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            std::fs::write(root.join("24").join("io"), "write_bytes 10000000\n").expect("the second io is written");
            std::fs::write(root.join("12").join("io"), "write_bytes 10000000\n").expect("the second io is written");
            std::fs::write(root.join("50").join("io"), "write_bytes 20345000\n").expect("the second io is written");
        })
    };
    let top = top_processes(dir.path(), test_ticks(), ONE_SECOND, rewrite)
        .await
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
            std::fs::write(root.join("9").join("stat"), "9 (cargo) R 1 1 1 1 1 0 1 1 1 1 4 1\n")
                .and_then(|()| std::fs::write(root.join("9").join("io"), "write_bytes 5000000\n"))
                .expect("the second stat is written");
        })
    };
    let top = top_processes(dir.path(), test_ticks(), ONE_SECOND, rewrite)
        .await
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
            std::fs::write(root.join("8").join("stat"), "8 (writer) R 1 1 1 1 1 0 1 1 1 1 500 0\n")
                .and_then(|()| std::fs::write(root.join("8").join("io"), "write_bytes 0\n"))
                .expect("the second stat is written");
        })
    };
    let top = top_processes(dir.path(), test_ticks(), ONE_SECOND, rewrite)
        .await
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
            std::fs::write(root.join("41").join("stat"), "41 (long) R 1 1 1 1 1 0 1 1 1 1 100 0\n")
                .and_then(|()| std::fs::write(root.join("41").join("io"), "write_bytes 0\n"))
                .expect("the second stat is written");
        })
    };
    let top = top_processes(dir.path(), test_ticks(), ONE_SECOND, rewrite)
        .await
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
            std::fs::write(root.join("51").join("stat"), "51 (clear) R 1 1 1 1 1 0 1 1 1 1 100 0\n")
                .and_then(|()| std::fs::write(root.join("51").join("io"), "write_bytes 0\n"))
                .expect("the second stat is written");
        })
    };
    let top = top_processes(dir.path(), test_ticks(), ONE_SECOND, rewrite)
        .await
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
