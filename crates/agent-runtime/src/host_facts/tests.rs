//! Unit tests of the host facts readers, against a fake procfs and a fake statvfs provider.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use agent_core::hostctl::{CpuFacts, DiskFacts, LoadFacts, MemoryFacts, TestLockFacts};

use crate::debug::machine::{StatvfsProvider, StatvfsStats};

use super::into_lines;
use super::{SIZES_REMEASURE, SizesCache, cpu_split, disk_facts, load_facts, memory_facts, test_lock_facts};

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
