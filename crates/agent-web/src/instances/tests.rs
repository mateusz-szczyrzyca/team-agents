//! Unit tests of the instances page: the readings of `/proc` on fixed texts, the virtual file systems and the markup.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{
    CpuSampler, CpuTimes, Disk, Host, Load, Memory, Mount, ParseError, Tenths, Usage, cpu_use, markup, parse_cpu_stat,
    parse_loadavg, parse_meminfo, parse_mounts, parse_uptime,
};

/// `/proc/stat` of a small machine: the sum line first, then one line for a CPU.
const STAT: &str = "cpu  4705 150 1120 16250 520 0 30 0 0 0\ncpu0 4705 150 1120 16250 520 0 30 0 0 0\nintr 1 2 3\n";

/// `/proc/meminfo` with the four lines the page reads and others it ignores.
const MEMINFO: &str = "MemTotal:       16384000 kB\nMemFree:         1000000 kB\nMemAvailable:    8192000 kB\nBuffers:           10 kB\nSwapTotal:       2048000 kB\nSwapFree:        1024000 kB\n";

/// `/proc/self/mounts` with virtual file systems, a space in a mount point, a share and a second mount of a device.
const MOUNTS: &str = "sysfs /sys sysfs rw 0 0\nproc /proc proc rw 0 0\n/dev/sda1 / ext4 rw 0 0\ntmpfs /run tmpfs rw 0 0\n/dev/sda2 /mnt/my\\040disk xfs rw 0 0\noverlay /var/lib/o overlay rw 0 0\nserver:/export /srv nfs4 rw 0 0\ncgroup2 /sys/fs/cgroup cgroup2 rw 0 0\ndevtmpfs /dev devtmpfs rw 0 0\n/dev/sda1 /bind ext4 rw 0 0\n";

/// A host with fixed readings, named `name`.
fn host(name: &str) -> Host {
    Host {
        name: name.to_owned(),
        uptime: Duration::from_mins(3 * 1440 + 4 * 60 + 5),
        load: Load {
            one: 0.5,
            five: 0.25,
            fifteen: 0.125,
        },
        cpu: Some(Tenths(505)),
        memory: Memory {
            total: 16_384_000,
            available: 8_192_000,
            swap_total: 2_048_000,
            swap_free: 1_024_000,
        },
        disks: vec![
            Disk {
                mount: Mount {
                    source: "/dev/sda1".to_owned(),
                    point: PathBuf::from("/"),
                    fs_type: "ext4".to_owned(),
                },
                usage: Usage::Known {
                    total: 100 << 30,
                    free: 40 << 30,
                },
            },
            Disk {
                mount: Mount {
                    source: "/dev/sdb1".to_owned(),
                    point: PathBuf::from("/data"),
                    fs_type: "xfs".to_owned(),
                },
                usage: Usage::Unreadable,
            },
        ],
        home: None,
    }
}

#[test]
fn stat_sums_the_states_and_counts_iowait_as_idle() {
    let times = parse_cpu_stat(STAT).expect("a cpu line");
    assert_eq!(
        times,
        CpuTimes {
            total: 22_775,
            idle: 16_770
        }
    );
}

#[test]
fn stat_without_a_cpu_line_is_missing_it() {
    let error = parse_cpu_stat("intr 1 2 3\n").expect_err("no cpu line");
    assert!(matches!(error, ParseError::Missing { field: "cpu line" }));
}

#[test]
fn stat_with_a_word_for_a_counter_names_the_field() {
    let error = parse_cpu_stat("cpu  1 2 x 4 5 6 7 8\n").expect_err("a bad counter");
    assert!(matches!(
        error,
        ParseError::Number {
            field: "cpu counter",
            ..
        }
    ));
}

#[test]
fn cpu_use_is_the_busy_share_of_the_interval_in_tenths() {
    let before = CpuTimes { total: 1000, idle: 800 };
    let after = CpuTimes { total: 1100, idle: 850 };
    assert_eq!(cpu_use(before, after), Some(Tenths(500)));
}

#[test]
fn cpu_use_is_none_without_ticks_or_when_a_counter_goes_back() {
    let before = CpuTimes { total: 1000, idle: 800 };
    assert_eq!(cpu_use(before, before), None);
    assert_eq!(cpu_use(before, CpuTimes { total: 900, idle: 700 }), None);
}

#[test]
fn meminfo_gives_memory_and_swap_in_kibibytes() {
    assert_eq!(
        parse_meminfo(MEMINFO).expect("a meminfo"),
        Memory {
            total: 16_384_000,
            available: 8_192_000,
            swap_total: 2_048_000,
            swap_free: 1_024_000,
        }
    );
}

#[test]
fn meminfo_without_available_memory_names_it() {
    let text = MEMINFO.replace("MemAvailable:    8192000 kB\n", "");
    let error = parse_meminfo(&text).expect_err("no MemAvailable");
    assert!(matches!(error, ParseError::Missing { field: "MemAvailable" }));
}

#[test]
fn loadavg_gives_the_three_averages() {
    assert_eq!(
        parse_loadavg("0.52 0.48 0.40 1/234 5678\n").expect("a loadavg"),
        Load {
            one: 0.52,
            five: 0.48,
            fifteen: 0.40
        }
    );
}

#[test]
fn loadavg_with_a_word_names_the_field() {
    let error = parse_loadavg("a 0.48 0.40 1/2 3").expect_err("a bad load");
    assert!(matches!(error, ParseError::Decimal { field: "load", .. }));
}

#[test]
fn uptime_is_the_first_field_in_whole_seconds() {
    assert_eq!(
        parse_uptime("12345.67 54321.00\n").expect("an uptime"),
        Duration::from_secs(12_345)
    );
}

#[test]
fn mounts_leave_out_virtual_file_systems_and_a_second_mount_of_a_device() {
    let points: Vec<_> = parse_mounts(MOUNTS).into_iter().map(|mount| mount.point).collect();
    assert_eq!(
        points,
        vec![PathBuf::from("/"), PathBuf::from("/mnt/my disk"), PathBuf::from("/srv")]
    );
}

#[test]
fn mounts_keep_the_device_and_the_kind() {
    let mounts = parse_mounts(MOUNTS);
    assert_eq!(
        mounts.first(),
        Some(&Mount {
            source: "/dev/sda1".to_owned(),
            point: PathBuf::from("/"),
            fs_type: "ext4".to_owned(),
        })
    );
}

#[test]
fn the_sampler_has_no_use_after_one_reading_and_one_after_two() {
    let sampler = CpuSampler::default();
    let start = Instant::now();
    assert_eq!(sampler.observe(start, CpuTimes { total: 1000, idle: 800 }), None);
    assert_eq!(
        sampler.observe(start + Duration::from_secs(1), CpuTimes { total: 1100, idle: 850 }),
        Some(Tenths(500))
    );
}

#[test]
fn the_sampler_keeps_the_interval_while_readings_come_faster_than_it() {
    let sampler = CpuSampler::default();
    let start = Instant::now();
    sampler.observe(start, CpuTimes { total: 1000, idle: 800 });
    sampler.observe(start + Duration::from_secs(1), CpuTimes { total: 1100, idle: 850 });
    let quick = sampler.observe(start + Duration::from_millis(1100), CpuTimes { total: 1101, idle: 851 });
    assert_eq!(quick, Some(Tenths(500)));
}

#[test]
fn the_markup_shows_one_section_per_host_with_its_readings() {
    let html = markup(&[host("box")]).into_string();
    assert!(html.contains("data-host=\"box\""), "{html}");
    assert!(html.contains("data-metric=\"cpu\" data-value=\"505\""), "{html}");
    assert!(
        html.contains("data-metric=\"memory\" data-used=\"8192000\" data-total=\"16384000\""),
        "{html}"
    );
    assert!(
        html.contains("data-metric=\"swap\" data-used=\"1024000\" data-total=\"2048000\""),
        "{html}"
    );
    assert!(html.contains("data-metric=\"uptime\" data-value=\"273900\""), "{html}");
    assert!(html.contains("data-metric=\"load\""), "{html}");
}

#[test]
fn the_markup_lists_each_file_system_and_marks_an_unreadable_one() {
    let html = markup(&[host("box")]).into_string();
    assert!(
        html.contains("data-mount=\"/\" data-total=\"107374182400\" data-free=\"42949672960\""),
        "{html}"
    );
    assert!(
        html.contains("data-mount=\"/data\" data-total=\"unreadable\""),
        "{html}"
    );
}

#[test]
fn the_markup_says_measuring_while_the_home_has_no_size() {
    let html = markup(&[host("box")]).into_string();
    assert!(
        html.contains("data-metric=\"home-size\" data-state=\"measuring\""),
        "{html}"
    );
}

#[test]
fn the_markup_says_unknown_when_the_cpu_has_no_use_yet() {
    let mut idle = host("box");
    idle.cpu = None;
    let html = markup(&[idle]).into_string();
    assert!(html.contains("data-metric=\"cpu\" data-value=\"none\""), "{html}");
}

#[test]
fn the_markup_escapes_the_name_of_a_host() {
    let html = markup(&[host("<b>\"x\"")]).into_string();
    assert!(!html.contains("<b>"), "{html}");
    assert!(html.contains("&lt;b&gt;"), "{html}");
}

#[test]
fn the_markup_has_a_section_for_each_of_two_hosts() {
    let html = markup(&[host("one"), host("two")]).into_string();
    assert!(
        html.contains("data-host=\"one\"") && html.contains("data-host=\"two\""),
        "{html}"
    );
}

use std::sync::Arc;

use super::{Readings, STALE_AFTER, SamplerError, join_sampler, read_disks, usage};
use crate::worktrees::{Failure, Outcome};

/// How long a test waits for the background sampler to have an interval.
const SAMPLER_WAIT: Duration = Duration::from_secs(10);

/// `/proc/self/mounts` lines of pseudo file systems that are mounted on a desktop and are not storage.
const PSEUDO_MOUNTS: &str = "portal /run/user/1000/doc fuse.portal rw 0 0\nportal /run/user/1000/doc fuse.portal rw 0 0\ngvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\nselinuxfs /sys/fs/selinux selinuxfs rw 0 0\n/dev/nvme0n1p2 / ext4 rw 0 0\n";

/// A mount of `fs_type` at `point`, with a source that is not a device.
fn mount_at(point: &std::path::Path, fs_type: &str) -> Mount {
    Mount {
        source: "test".to_owned(),
        point: point.to_owned(),
        fs_type: fs_type.to_owned(),
    }
}

#[test]
fn mounts_leave_out_the_fuse_pseudo_file_systems_and_selinuxfs() {
    let points: Vec<_> = parse_mounts(PSEUDO_MOUNTS)
        .into_iter()
        .map(|mount| mount.point)
        .collect();
    assert_eq!(points, vec![PathBuf::from("/")]);
}

#[test]
fn a_second_mount_of_a_device_with_an_escaped_name_is_left_out() {
    let text = "/dev/disk/by-label/my\\040disk /a ext4 rw 0 0\n/dev/disk/by-label/my\\040disk /b ext4 rw 0 0\n";
    let points: Vec<_> = parse_mounts(text).into_iter().map(|mount| mount.point).collect();
    assert_eq!(points, vec![PathBuf::from("/a")]);
}

#[test]
fn mounts_that_share_a_name_that_is_not_a_device_are_both_kept() {
    let text = "none /a ext4 rw 0 0\nnone /b ext4 rw 0 0\n";
    let points: Vec<_> = parse_mounts(text).into_iter().map(|mount| mount.point).collect();
    assert_eq!(points, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
}

#[test]
fn the_usage_of_a_mounted_directory_has_a_size_and_no_more_free_space_than_that() -> Result<(), std::io::Error> {
    let directory = tempfile::tempdir()?;
    let Usage::Known { total, free } = usage(&mount_at(directory.path(), "ext4")) else {
        panic!("a temporary directory must be readable");
    };
    assert!(total > 0, "{total}");
    assert!(free <= total, "{free} > {total}");
    Ok(())
}

#[test]
fn the_usage_of_a_path_that_does_not_exist_is_unreadable() -> Result<(), std::io::Error> {
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("gone");
    assert_eq!(usage(&mount_at(&missing, "ext4")), Usage::Unreadable);
    Ok(())
}

#[test]
fn a_file_system_with_no_blocks_is_not_listed_and_an_unreadable_one_is() -> Result<(), std::io::Error> {
    let directory = tempfile::tempdir()?;
    let missing = directory.path().join("gone");
    let mounts = vec![
        mount_at(std::path::Path::new("/proc"), "ext4"),
        mount_at(directory.path(), "ext4"),
        mount_at(&missing, "ext4"),
    ];
    let listed: Vec<_> = read_disks(mounts).into_iter().map(|disk| disk.mount.point).collect();
    assert_eq!(listed, vec![directory.path().to_owned(), missing]);
    Ok(())
}

#[test]
fn the_sampler_starts_a_new_interval_when_the_last_reading_is_long_past() {
    let sampler = CpuSampler::default();
    let start = Instant::now();
    sampler.observe(start, CpuTimes { total: 1000, idle: 800 });
    let hour = start + Duration::from_secs(3600);
    assert_eq!(sampler.observe(hour, CpuTimes { total: 5000, idle: 900 }), None);
    assert_eq!(
        sampler.observe(hour + CPU_SECOND, CpuTimes { total: 5100, idle: 950 }),
        Some(Tenths(500))
    );
}

/// One second: the distance of two readings that make an interval.
const CPU_SECOND: Duration = Duration::from_secs(1);

#[test]
fn the_sampler_answers_the_last_interval_until_it_is_stale() {
    let sampler = CpuSampler::default();
    let start = Instant::now();
    sampler.observe(start, CpuTimes { total: 1000, idle: 800 });
    sampler.observe(start + CPU_SECOND, CpuTimes { total: 1100, idle: 850 });
    assert_eq!(sampler.current(start + CPU_SECOND + CPU_SECOND), Some(Tenths(500)));
    assert_eq!(sampler.current(start + CPU_SECOND + STALE_AFTER + CPU_SECOND), None);
}

#[test]
fn a_forgotten_sampler_has_no_use() {
    let sampler = CpuSampler::default();
    let start = Instant::now();
    sampler.observe(start, CpuTimes { total: 1000, idle: 800 });
    sampler.observe(start + CPU_SECOND, CpuTimes { total: 1100, idle: 850 });
    sampler.forget();
    assert_eq!(sampler.current(start + CPU_SECOND), None);
}

#[tokio::test]
async fn the_background_sampler_has_the_cpu_use_without_a_request() -> Result<(), Box<dyn std::error::Error>> {
    let readings = Arc::new(Readings::default());
    assert!(readings.ensure_sampler(), "a runtime is running");
    let deadline = tokio::time::Instant::now() + SAMPLER_WAIT;
    while readings.cpu_now().is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the sampler gave no interval in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[test]
fn the_sampler_cannot_start_outside_a_runtime() {
    assert!(!Readings::default().ensure_sampler());
}

#[test]
fn the_markup_says_why_the_home_cannot_be_measured() {
    let mut failed = host("box");
    failed.home = Some(Outcome::Failed(Failure::Unreadable));
    let html = markup(&[failed]).into_string();
    assert!(
        html.contains("data-metric=\"home-size\" data-state=\"failed\""),
        "{html}"
    );
    assert!(html.contains("cannot be measured: a file cannot be read"), "{html}");
}

#[test]
fn the_free_space_is_what_a_user_can_write_in_fragment_size_units() {
    let stat = rustix::fs::StatVfs {
        f_bsize: 4096,
        f_frsize: 1024,
        f_blocks: 1000,
        f_bfree: 300,
        f_bavail: 200,
        f_files: 0,
        f_ffree: 0,
        f_favail: 0,
        f_fsid: 0,
        f_flag: rustix::fs::StatVfsMountFlags::empty(),
        f_namemax: 255,
    };
    assert_eq!(
        super::usage_of(&stat),
        Usage::Known {
            total: 1_024_000,
            free: 204_800
        }
    );
}

#[tokio::test]
async fn stopping_the_sampler_ends_its_task_and_joins_it() -> Result<(), Box<dyn std::error::Error>> {
    let readings = Readings::default();
    assert!(readings.ensure_sampler(), "a runtime is running");
    assert!(readings.sampler_running());

    readings.stop().await?;

    assert!(!readings.sampler_running());
    Ok(())
}

#[tokio::test]
async fn stopping_a_sampler_that_never_started_is_not_an_error() -> Result<(), Box<dyn std::error::Error>> {
    Readings::default().stop().await?;
    Ok(())
}

#[tokio::test]
async fn a_panicked_sampler_task_is_reported_when_it_is_joined() {
    let task = tokio::spawn(async { panic!("the sampler broke") });
    let result = join_sampler(task).await;
    assert!(matches!(result, Err(SamplerError::Panicked(source)) if source.is_panic()));
}

#[tokio::test]
async fn an_aborted_sampler_task_is_joined_without_an_error() -> Result<(), Box<dyn std::error::Error>> {
    let task = tokio::spawn(std::future::pending());
    task.abort();
    join_sampler(task).await?;
    Ok(())
}

#[tokio::test]
async fn stopping_the_readings_reports_a_sampler_task_that_had_panicked() {
    let readings = Readings::default();
    let task = tokio::spawn(async { panic!("the sampler broke") });
    // A task that has not run yet would be cancelled by the abort of `stop`, not seen as panicked.
    while !task.is_finished() {
        tokio::task::yield_now().await;
    }
    *readings.task_slot() = Some(task);

    let result = readings.stop().await;

    assert!(matches!(result, Err(SamplerError::Panicked(source)) if source.is_panic()));
    assert!(!readings.sampler_running());
}
