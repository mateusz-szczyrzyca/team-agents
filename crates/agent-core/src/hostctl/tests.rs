//! Unit tests of the configuration, the bounds and the rate limit of `agent hostctl`.

use std::path::Path;
use std::time::{Duration, Instant};

use super::{
    CpuFacts, DiskFacts, HostFacts, LoadFacts, MemoryFacts, TopCpuProcess, TopDiskProcess, TopProcesses, host_report,
    host_report_with,
};
use super::{HostConfig, NotificationError, RateLimit, TEXT_MAX_BYTES, TITLE_MAX_CHARS, check_notification};
use super::{HostConfigError, HostOutcome, HostReply, HostRequest, HostVerb, RestartMode};
use super::{HostInstallFacts, LiveFacts, SizeFacts, SizesFacts, TestLockFacts, TestLockHolder};

/// Every section of [`HostFacts`] readable, with the fixture's known values.
fn base_facts() -> HostFacts {
    HostFacts {
        load: Ok(LoadFacts {
            one: 50.12,
            five: 74.5,
            fifteen: 105.87,
            cpus: 8,
        }),
        cpu: Ok(CpuFacts {
            busy_percent: 24.7,
            idle_percent: 13.2,
            wait_percent: 61.4,
            blocked: 22,
            sample_seconds: 1,
        }),
        memory: Ok(MemoryFacts {
            used_gib: 40.16,
            total_gib: 62.71,
            available_gib: 21.34,
            swap_used_gib: 0.0,
            swap_total_gib: 4.0,
        }),
        disk: Ok(DiskFacts {
            free_gib: 512.33,
            size_gib: 1024.0,
            used_percent: 49.97,
        }),
        services: Ok(vec![
            "team-agents-daemon.service active since 2027-01-01 12:34:56 CET".into(),
        ]),
        top: Ok(TopProcesses {
            cpu: vec![],
            disk: vec![],
            unreadable: 0,
        }),
    }
}

/// A configuration with every key of the design, as `config/hostctl.example.toml` has them.
const DESIGN: &str = r#"
socket = "%t/team-agents-hostctl/hostctl.sock"
agents_home = "/home/you/agents"
units = ["team-agents-daemon.service", "team-agents-web.service"]
origin = "https://example.com/you/team-agents.git"
image = "localhost/team-agents"
build = ["make", "container-build"]
notify = ["/home/you/bin/notify-owner"]
wait_minutes = 240
restarts_per_hour = 4
allow_force = false
"#;

#[test]
fn the_configuration_refuses_unknown_keys() {
    let text = format!("{DESIGN}\nsocket_mode = 384\n");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(
        matches!(result, Err(HostConfigError::Parse { .. })),
        "a key the configuration does not know is refused as a parse error"
    );
}

#[test]
fn the_design_configuration_is_read_with_the_runtime_directory_expanded() {
    let config = HostConfig::from_toml_str(DESIGN, Some(Path::new("/run/user/1000"))).expect("the design");

    assert_eq!(
        config.socket(),
        Path::new("/run/user/1000/team-agents-hostctl/hostctl.sock")
    );
    assert_eq!(config.restarts_per_hour(), 4);
    assert_eq!(config.wait_minutes(), 240);
}

#[test]
fn notify_refuses_an_oversized_text() {
    let text = "x".repeat(TEXT_MAX_BYTES + 1);

    let err = check_notification("a title", &text).expect_err("a text over the bound");

    assert_eq!(
        err,
        NotificationError::TextTooLong {
            len: TEXT_MAX_BYTES + 1,
            max: TEXT_MAX_BYTES,
        }
    );
}

#[test]
fn notify_refuses_an_oversized_title() {
    let title = "t".repeat(TITLE_MAX_CHARS + 1);

    let err = check_notification(&title, "a text").expect_err("a title over the bound");

    assert_eq!(
        err,
        NotificationError::TitleTooLong {
            len: TITLE_MAX_CHARS + 1,
            max: TITLE_MAX_CHARS,
        }
    );
}

#[test]
fn notify_is_rate_limited() {
    let start = Instant::now();
    let mut limit = RateLimit::new(30, Duration::from_secs(3600));
    for _ in 0..30 {
        assert!(limit.admit(start), "the first 30 requests of the hour are admitted");
    }

    assert!(!limit.admit(start), "the 31st request within an hour is refused");
    assert!(
        limit.admit(start + Duration::from_secs(3600)),
        "an hour later the window is free again"
    );
}

#[test]
fn the_example_configuration_of_the_repository_is_read() {
    let text = include_str!("../../../../config/hostctl.example.toml");

    let config = HostConfig::from_toml_str(text, Some(Path::new("/run/user/1000"))).expect("the shipped example");

    assert_eq!(config.restarts_per_hour(), 4);
}

#[test]
fn a_socket_path_without_the_runtime_placeholder_is_taken_as_it_is() {
    let text = DESIGN.replace("%t/team-agents-hostctl/hostctl.sock", "/run/hostctl.sock");

    let config = HostConfig::from_toml_str(&text, None).expect("an absolute socket path needs no runtime directory");

    assert_eq!(config.socket(), Path::new("/run/hostctl.sock"));
}

#[test]
fn a_socket_path_with_the_placeholder_needs_the_runtime_directory() {
    let result = HostConfig::from_toml_str(DESIGN, None);

    assert!(matches!(
        result,
        Err(HostConfigError::NoRuntimeDir { ref socket }) if socket == "%t/team-agents-hostctl/hostctl.sock"
    ));
}

#[test]
fn an_empty_build_command_is_refused() {
    let text = DESIGN.replace("build = [\"make\", \"container-build\"]", "build = []");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::EmptyCommand { key: "build" })));
}

#[test]
fn an_empty_notify_command_is_refused() {
    let text = DESIGN.replace("notify = [\"/home/you/bin/notify-owner\"]", "notify = []");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::EmptyCommand { key: "notify" })));
}

#[test]
fn zero_wait_minutes_is_refused() {
    let text = DESIGN.replace("wait_minutes = 240", "wait_minutes = 0");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::NoWaitTime)));
}

#[test]
fn a_notify_request_round_trips_through_json() {
    let request = HostRequest::Notify {
        title: "Merged".to_owned(),
        text: "Round 2 is merged.".to_owned(),
        from: "supervisor".to_owned(),
    };

    let json = serde_json::to_string(&request).expect("a request serialises");
    let back: HostRequest = serde_json::from_str(&json).expect("the request reads back");

    assert_eq!(
        json,
        r#"{"verb":"notify","title":"Merged","text":"Round 2 is merged.","from":"supervisor"}"#
    );
    assert_eq!(back, request);
}

#[test]
fn a_request_with_an_unknown_field_is_refused() {
    let result = serde_json::from_str::<HostRequest>(r#"{"verb":"status","from":"x","extra":1}"#);

    assert!(result.expect_err("an unknown field").is_data());
}

#[test]
fn a_status_request_without_from_has_an_empty_from() {
    let request: HostRequest = serde_json::from_str(r#"{"verb":"status"}"#).expect("a status request");

    assert_eq!(request.verb(), HostVerb::Status);
    assert_eq!(request.from(), "");
}

#[test]
fn a_reply_is_one_json_object_with_the_outcome_in_snake_case() {
    let reply = HostReply {
        outcome: HostOutcome::Refused,
        text: "a restart runs".to_owned(),
    };

    let json = serde_json::to_string(&reply).expect("a reply serialises");
    let back: HostReply = serde_json::from_str(&json).expect("the reply reads back");

    assert_eq!(json, r#"{"outcome":"refused","text":"a restart runs"}"#);
    assert_eq!(back, reply);
}

#[test]
fn every_verb_has_its_name_as_it_is_written_in_a_request() {
    assert_eq!(HostVerb::Status.name(), "status");
    assert_eq!(HostVerb::Notify.name(), "notify");
}

#[test]
fn the_host_request_round_trips_on_the_wire() {
    let json = r#"{"verb":"host","from":"x"}"#;
    let request: HostRequest = serde_json::from_str(json).expect("a host request reads");
    assert_eq!(request, HostRequest::Host { from: "x".into() });
    assert_eq!(serde_json::to_string(&request).expect("a host request writes"), json);
    assert_eq!(request.verb(), HostVerb::Host);
    assert_eq!(HostVerb::Host.name(), "host");
    assert_eq!(request.from(), "x");
}

#[test]
fn a_host_request_without_from_has_an_empty_from() {
    let request: HostRequest = serde_json::from_str(r#"{"verb":"host"}"#).expect("a host request");
    assert_eq!(request, HostRequest::Host { from: String::new() });
}

#[test]
fn host_report_prints_every_section_in_order() {
    let facts = HostFacts {
        load: Ok(LoadFacts {
            one: 50.12,
            five: 74.5,
            fifteen: 105.87,
            cpus: 8,
        }),
        cpu: Ok(CpuFacts {
            busy_percent: 24.7,
            idle_percent: 13.2,
            wait_percent: 61.4,
            blocked: 22,
            sample_seconds: 1,
        }),
        memory: Ok(MemoryFacts {
            used_gib: 40.16,
            total_gib: 62.71,
            available_gib: 21.34,
            swap_used_gib: 0.0,
            swap_total_gib: 4.0,
        }),
        disk: Ok(DiskFacts {
            free_gib: 512.33,
            size_gib: 1024.0,
            used_percent: 49.97,
        }),
        services: Ok(vec![
            "team-agents-daemon.service active since 2027-01-01 12:34:56 CET".into(),
            "team-agents-web.service active since 2027-01-01 08:01:02 CET".into(),
            "agent-hostctl: this service, agent 1.2.3, up since 2027-01-01 12:00:00 CET".into(),
        ]),
        top: Ok(TopProcesses {
            cpu: Vec::new(),
            disk: Vec::new(),
            unreadable: 0,
        }),
    };
    assert_eq!(
        host_report(&facts),
        "load: 1m 50.12 5m 74.50 15m 105.87 · cpus 8\n\
         cpu over 1 s: busy 24.7% · idle 13.2% · waiting on disk 61.4% · blocked on disk 22 processes\n\
         memory: 40.16 of 62.71 GiB used, 21.34 GiB available · swap 0.00 of 4.00 GiB used\n\
         disk: 512.33 GiB free of 1024.00 GiB (50.0% used) on the filesystem of AGENTS_HOME\n\
         services:\n\
         team-agents-daemon.service active since 2027-01-01 12:34:56 CET\n\
         team-agents-web.service active since 2027-01-01 08:01:02 CET\n\
         agent-hostctl: this service, agent 1.2.3, up since 2027-01-01 12:00:00 CET"
    );
}

#[test]
fn host_report_with_prints_the_live_test_lock_and_sizes_sections() {
    let facts = base_facts();
    let install = HostInstallFacts {
        live: Ok(LiveFacts {
            running: Ok("main-abc1234".to_owned()),
            origin: Some(Ok("def5678".to_owned())),
        }),
        test_lock: Ok(TestLockFacts {
            holder: Some(TestLockHolder {
                label: "rust-tests".to_owned(),
                task: Some("task-20261231-120000-abcd".to_owned()),
                minutes: 7,
            }),
        }),
        sizes: Ok(SizesFacts {
            verify: SizeFacts {
                gib: 12.0,
                complete: true,
            },
            history: SizeFacts {
                gib: 0.5,
                complete: true,
            },
            measured_minutes: 2,
        }),
    };
    assert_eq!(
        host_report_with(&facts, &install),
        "load: 1m 50.12 5m 74.50 15m 105.87 · cpus 8\n\
         cpu over 1 s: busy 24.7% · idle 13.2% · waiting on disk 61.4% · blocked on disk 22 processes\n\
         memory: 40.16 of 62.71 GiB used, 21.34 GiB available · swap 0.00 of 4.00 GiB used\n\
         disk: 512.33 GiB free of 1024.00 GiB (50.0% used) on the filesystem of AGENTS_HOME\n\
         live main-abc1234 · origin/main def5678 (ahead)\n\
         test lock: held by rust-tests task task-20261231-120000-abcd for 7 min\n\
         sizes: verify 12.00 GiB · history 0.50 GiB · measured 2 min ago\n\
         services:\n\
         team-agents-daemon.service active since 2027-01-01 12:34:56 CET"
    );
}

#[test]
fn host_report_with_names_a_free_lock_and_a_partial_size() {
    let facts = HostFacts {
        load: Err("cannot read loadavg".into()),
        cpu: Err("cannot read stat".into()),
        memory: Err("cannot read meminfo".into()),
        disk: Err("cannot statvfs the filesystem of AGENTS_HOME".into()),
        services: Err("systemctl show failed".into()),
        top: Ok(TopProcesses {
            cpu: Vec::new(),
            disk: Vec::new(),
            unreadable: 0,
        }),
    };
    let install = HostInstallFacts {
        live: Ok(LiveFacts {
            running: Err("cannot run podman".into()),
            origin: None,
        }),
        test_lock: Ok(TestLockFacts { holder: None }),
        sizes: Ok(SizesFacts {
            verify: SizeFacts {
                gib: 64.0,
                complete: false,
            },
            history: SizeFacts {
                gib: 0.0,
                complete: true,
            },
            measured_minutes: 0,
        }),
    };
    assert_eq!(
        host_report_with(&facts, &install),
        "load: not readable (cannot read loadavg)\n\
         cpu: not readable (cannot read stat)\n\
         memory: not readable (cannot read meminfo)\n\
         disk: not readable (cannot statvfs the filesystem of AGENTS_HOME)\n\
         live not readable (cannot run podman) · origin not set\n\
         test lock: free\n\
         sizes: verify more than 64.00 GiB (not all counted) · history 0.00 GiB · measured 0 min ago\n\
         services: not readable (systemctl show failed)"
    );
}

#[test]
fn host_report_names_an_unreadable_section_and_keeps_the_others() {
    let facts = HostFacts {
        load: Ok(LoadFacts {
            one: 1.0,
            five: 2.0,
            fifteen: 3.0,
            cpus: 4,
        }),
        cpu: Err("cannot read /proc/stat: permission denied".into()),
        memory: Err("cannot read /proc/meminfo: no such file".into()),
        disk: Ok(DiskFacts {
            free_gib: 1.0,
            size_gib: 2.0,
            used_percent: 50.0,
        }),
        services: Ok(vec![
            "team-agents-daemon.service active since 2027-01-01 12:00:00 CET".into(),
        ]),
        top: Ok(TopProcesses {
            cpu: Vec::new(),
            disk: Vec::new(),
            unreadable: 0,
        }),
    };
    assert_eq!(
        host_report(&facts),
        "load: 1m 1.00 5m 2.00 15m 3.00 · cpus 4\n\
         cpu: not readable (cannot read /proc/stat: permission denied)\n\
         memory: not readable (cannot read /proc/meminfo: no such file)\n\
         disk: 1.00 GiB free of 2.00 GiB (50.0% used) on the filesystem of AGENTS_HOME\n\
         services:\n\
         team-agents-daemon.service active since 2027-01-01 12:00:00 CET"
    );
}

#[test]
fn host_report_is_cut_at_4096_bytes() {
    let lines = (0..500)
        .map(|n| format!("unit-{n:03}.service active since 2027-01-01 12:00:00 CET"))
        .collect::<Vec<_>>();
    let facts = HostFacts {
        load: Ok(LoadFacts {
            one: 1.0,
            five: 2.0,
            fifteen: 3.0,
            cpus: 4,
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
            size_gib: 2.0,
            used_percent: 50.0,
        }),
        services: Ok(lines),
        top: Ok(TopProcesses {
            cpu: Vec::new(),
            disk: Vec::new(),
            unreadable: 0,
        }),
    };
    let report = host_report(&facts);
    assert!(report.len() <= 4096, "the report is {} bytes", report.len());
    assert!(report.ends_with("… (cut at 4096 bytes)"));
}

#[test]
fn the_cut_ends_after_a_whole_line_and_the_notice_is_on_its_own_line() {
    let lines = (0..500)
        .map(|n| format!("unit-{n:03}.service active since 2027-01-01 12:00:00 CET"))
        .collect::<Vec<_>>();
    let facts = HostFacts {
        load: Ok(LoadFacts {
            one: 1.0,
            five: 2.0,
            fifteen: 3.0,
            cpus: 4,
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
            size_gib: 2.0,
            used_percent: 50.0,
        }),
        services: Ok(lines),
        top: Ok(TopProcesses {
            cpu: Vec::new(),
            disk: Vec::new(),
            unreadable: 0,
        }),
    };
    let report = host_report(&facts);
    assert!(report.len() <= 4096, "the report is {} bytes", report.len());
    let body = report.strip_suffix("… (cut at 4096 bytes)").expect("the report is cut");
    assert!(
        body.ends_with('\n'),
        "the text before the notice ends in a whole line: {body:?}"
    );
    assert!(
        body.lines().last().is_some_and(|line| line.starts_with("unit-")),
        "the last line before the notice is a whole unit line: {body:?}"
    );
}

#[test]
fn the_report_lists_the_top_processes_of_cpu_and_disk() {
    let top = HostFacts {
        load: Ok(LoadFacts {
            one: 50.12,
            five: 74.5,
            fifteen: 105.87,
            cpus: 8,
        }),
        cpu: Ok(CpuFacts {
            busy_percent: 24.7,
            idle_percent: 13.2,
            wait_percent: 61.4,
            blocked: 22,
            sample_seconds: 1,
        }),
        memory: Ok(MemoryFacts {
            used_gib: 40.16,
            total_gib: 62.71,
            available_gib: 21.34,
            swap_used_gib: 0.0,
            swap_total_gib: 4.0,
        }),
        disk: Ok(DiskFacts {
            free_gib: 512.33,
            size_gib: 1024.0,
            used_percent: 49.97,
        }),
        services: Ok(vec![
            "team-agents-daemon.service active since 2027-01-01 12:34:56 CET".into(),
        ]),
        top: Ok(TopProcesses {
            cpu: vec![
                TopCpuProcess {
                    comm: "rustc".into(),
                    cpu_percent: 83.4,
                    task: Some("task-20270101-010203-ab12".into()),
                },
                TopCpuProcess {
                    comm: "agent".into(),
                    cpu_percent: 50.0,
                    task: None,
                },
                TopCpuProcess {
                    comm: "nvidia".into(),
                    cpu_percent: 3.4,
                    task: None,
                },
            ],
            disk: vec![
                TopDiskProcess {
                    comm: "cargo".into(),
                    mb_written: 12.35,
                    task: Some("task-20270101-010203-ab12".into()),
                },
                TopDiskProcess {
                    comm: "agent".into(),
                    mb_written: 2.0,
                    task: None,
                },
            ],
            unreadable: 2,
        }),
    };
    assert_eq!(
        host_report(&top),
        "load: 1m 50.12 5m 74.50 15m 105.87 · cpus 8\n\
         cpu over 1 s: busy 24.7% · idle 13.2% · waiting on disk 61.4% · blocked on disk 22 processes\n\
         top cpu:\n\
         rustc 83.4% cpu [task task-20270101-010203-ab12]\n\
         agent 50.0% cpu\n\
         nvidia 3.4% cpu\n\
         top disk writes:\n\
         cargo 12.35 MB/s written [task task-20270101-010203-ab12]\n\
         agent 2.00 MB/s written\n\
         processes: 2 not readable\n\
         memory: 40.16 of 62.71 GiB used, 21.34 GiB available · swap 0.00 of 4.00 GiB used\n\
         disk: 512.33 GiB free of 1024.00 GiB (50.0% used) on the filesystem of AGENTS_HOME\n\
         services:\n\
         team-agents-daemon.service active since 2027-01-01 12:34:56 CET"
    );
}

#[test]
fn the_report_omits_the_processors_line_when_every_process_was_readable() {
    let facts = HostFacts {
        load: Ok(LoadFacts {
            one: 1.0,
            five: 2.0,
            fifteen: 3.0,
            cpus: 4,
        }),
        cpu: Ok(CpuFacts {
            busy_percent: 10.0,
            idle_percent: 90.0,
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
            size_gib: 2.0,
            used_percent: 50.0,
        }),
        services: Ok(vec![]),
        top: Ok(TopProcesses {
            cpu: vec![TopCpuProcess {
                comm: "agent".into(),
                cpu_percent: 5.0,
                task: None,
            }],
            disk: vec![],
            unreadable: 0,
        }),
    };
    let report = host_report(&facts);
    assert!(
        !report.contains("not readable"),
        "no unreadable line without skipped processes: {report}"
    );
    assert!(report.contains("top cpu:\n"), "the top cpu section is there: {report}");
    assert!(report.contains("\nagent 5.0% cpu"), "the cpu line is there: {report}");
}

#[test]
fn the_report_names_an_unreadable_top_section_and_keeps_the_others() {
    let facts = HostFacts {
        load: Ok(LoadFacts {
            one: 1.0,
            five: 2.0,
            fifteen: 3.0,
            cpus: 4,
        }),
        cpu: Ok(CpuFacts {
            busy_percent: 10.0,
            idle_percent: 90.0,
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
            size_gib: 2.0,
            used_percent: 50.0,
        }),
        services: Ok(vec![]),
        top: Err("clock ticks per second unavailable: no such file".into()),
    };
    assert_eq!(
        host_report(&facts),
        "load: 1m 1.00 5m 2.00 15m 3.00 · cpus 4\n\
         cpu over 1 s: busy 10.0% · idle 90.0% · waiting on disk 0.0% · blocked on disk 0 processes\n\
         top processes: not readable (clock ticks per second unavailable: no such file)\n\
         memory: 0.00 of 1.00 GiB used, 1.00 GiB available · swap 0.00 of 0.00 GiB used\n\
         disk: 1.00 GiB free of 2.00 GiB (50.0% used) on the filesystem of AGENTS_HOME\n\
         services:"
    );
}

#[test]
fn a_notification_with_a_line_break_in_the_title_is_refused() {
    let err = check_notification("two\nlines", "a text").expect_err("a title is one line");

    assert_eq!(err, NotificationError::TitleControl);
}

#[test]
fn zero_restarts_per_hour_is_refused() {
    let text = DESIGN.replace("restarts_per_hour = 4", "restarts_per_hour = 0");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::NoRestartRate)));
}

#[test]
fn a_notification_text_with_a_control_character_is_refused() {
    for text in ["a\u{0}b", "a\u{1b}[31m red"] {
        let err = check_notification("a title", text).expect_err("a control character in the text");

        assert_eq!(err, NotificationError::TextControl);
    }
}

#[test]
fn a_notification_text_may_have_line_breaks_and_tabs() {
    let result = check_notification("a title", "first line\n\tindented line\r\nlast line");

    assert_eq!(result, Ok(()));
}

#[test]
fn a_restart_request_without_a_mode_waits_for_the_blockers() {
    let request: HostRequest = serde_json::from_str(r#"{"verb":"restart"}"#).expect("a restart request");

    assert!(matches!(
        request,
        HostRequest::Restart {
            mode: RestartMode::Wait,
            ..
        }
    ));
}

#[test]
fn a_restart_request_reads_its_mode() {
    let force: HostRequest = serde_json::from_str(r#"{"verb":"restart","mode":"force"}"#).expect("a forced restart");
    let wait: HostRequest = serde_json::from_str(r#"{"verb":"restart","mode":"wait"}"#).expect("a waiting restart");

    assert!(matches!(
        force,
        HostRequest::Restart {
            mode: RestartMode::Force,
            ..
        }
    ));
    assert!(matches!(
        wait,
        HostRequest::Restart {
            mode: RestartMode::Wait,
            ..
        }
    ));
}

#[test]
fn a_restart_request_with_an_unknown_mode_is_refused() {
    let error = serde_json::from_str::<HostRequest>(r#"{"verb":"restart","mode":"now"}"#)
        .expect_err("a mode that is not wait or force is refused");

    assert!(error.is_data(), "{error}");
}

#[test]
fn a_configuration_without_units_is_refused() {
    let text = DESIGN.replace(
        r#"units = ["team-agents-daemon.service", "team-agents-web.service"]"#,
        "units = []",
    );

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::NoUnits)));
}

#[test]
fn a_restart_counts_from_the_moment_it_runs() {
    let start = Instant::now();
    let hour = Duration::from_secs(3600);
    let mut limit = RateLimit::new(1, hour);

    assert!(limit.has_room(start));
    assert!(limit.admit(start + Duration::from_mins(61)));
    assert!(!limit.has_room(start + Duration::from_secs(3661)));
}

#[test]
fn a_check_of_the_limit_does_not_use_up_a_request() {
    let start = Instant::now();
    let mut limit = RateLimit::new(1, Duration::from_secs(3600));

    assert!(limit.has_room(start));
    assert!(limit.has_room(start));
    assert!(limit.admit(start));
}

#[test]
fn a_configuration_without_an_origin_is_read_with_none() {
    let text = DESIGN.replace("origin = \"https://example.com/you/team-agents.git\"\n", "");
    let config = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")))
        .expect("the file is read; rebuild refuses the missing origin");
    assert_eq!(config.origin(), None);
}

#[test]
fn an_empty_origin_is_the_same_as_none() {
    let text = DESIGN.replace("origin = \"https://example.com/you/team-agents.git\"", "origin = \"\"");
    let config = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000"))).expect("an empty origin is read");
    assert_eq!(config.origin(), None);
}

#[test]
fn an_origin_that_starts_with_a_dash_is_refused() {
    let text = DESIGN.replace(
        "https://example.com/you/team-agents.git",
        "--upload-pack=touch /tmp/marker",
    );
    assert!(
        matches!(
            HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000"))),
            Err(HostConfigError::BadOrigin { .. })
        ),
        "git would read a dash as an option of its command"
    );
}

#[test]
fn a_configuration_with_the_removed_clone_key_loads_without_an_origin() {
    let text = include_str!("../../tests/fixtures/hostctl-clone-without-origin.toml");

    let config = HostConfig::from_toml_str(text, Some(Path::new("/run/user/1000"))).expect("the old file is read");

    assert_eq!(
        config.origin(),
        None,
        "without an origin rebuild refuses; the file itself still loads"
    );
    assert_eq!(config.ignored_clone(), Some("/home/you/team-agents"));
}

#[test]
fn a_rebuild_request_without_a_mode_waits_for_the_blockers() {
    let request: HostRequest =
        serde_json::from_str(r#"{"verb":"rebuild","from":"tester"}"#).expect("a rebuild request");

    assert!(matches!(
        request,
        HostRequest::Rebuild {
            mode: RestartMode::Wait,
            ..
        }
    ));
}

#[test]
fn a_rebuild_request_reads_its_forced_mode() {
    let request: HostRequest =
        serde_json::from_str(r#"{"verb":"rebuild","mode":"force","from":"tester"}"#).expect("a forced rebuild");

    assert!(matches!(
        request,
        HostRequest::Rebuild {
            mode: RestartMode::Force,
            ..
        }
    ));
}

#[test]
fn a_waiting_rebuild_is_written_without_a_mode_so_an_older_service_reads_it() {
    let request = HostRequest::Rebuild {
        mode: RestartMode::Wait,
        from: "tester".to_owned(),
    };

    let line = serde_json::to_string(&request).expect("a rebuild request is written");

    assert_eq!(line, r#"{"verb":"rebuild","from":"tester"}"#);
}

#[test]
fn a_forced_rebuild_is_written_with_its_mode() {
    let request = HostRequest::Rebuild {
        mode: RestartMode::Force,
        from: "tester".to_owned(),
    };

    let line = serde_json::to_string(&request).expect("a rebuild request is written");

    assert_eq!(line, r#"{"verb":"rebuild","mode":"force","from":"tester"}"#);
}
