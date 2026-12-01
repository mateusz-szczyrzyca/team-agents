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
        uptime: Duration::from_secs(3 * 86_400 + 4 * 3_600 + 5 * 60),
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
