//! Table-driven unit tests for pure cgroup v2 decisions.

use std::str::FromStr;

use super::*;

#[test]
fn limit_files_table_covers_none_each_alone_and_all_three() {
    let cases: &[(RunLimits, &[(&str, &str)])] = &[
        (RunLimits::default(), &[]),
        (
            RunLimits {
                memory_max_mib: 512,
                cpu_percent: 0,
                tasks_max: 0,
            },
            &[
                ("memory.max", "536870912\n"),
                ("memory.swap.max", "0\n"),
                ("memory.oom.group", "1\n"),
            ],
        ),
        (
            RunLimits {
                memory_max_mib: 0,
                cpu_percent: 150,
                tasks_max: 0,
            },
            &[("cpu.max", "150000 100000\n")],
        ),
        (
            RunLimits {
                memory_max_mib: 0,
                cpu_percent: 0,
                tasks_max: 64,
            },
            &[("pids.max", "64\n")],
        ),
        (
            RunLimits {
                memory_max_mib: 64,
                cpu_percent: 50,
                tasks_max: 32,
            },
            &[
                ("memory.max", "67108864\n"),
                ("memory.swap.max", "0\n"),
                ("memory.oom.group", "1\n"),
                ("cpu.max", "50000 100000\n"),
                ("pids.max", "32\n"),
            ],
        ),
    ];

    for (limits, expected) in cases {
        let got = limits.limit_files().expect("valid limits");
        let expected_files: Vec<LimitFile> = expected
            .iter()
            .map(|(name, value)| LimitFile {
                name,
                value: (*value).to_owned(),
            })
            .collect();
        assert_eq!(got, expected_files, "limits={limits:?}");
    }
}

#[test]
fn limit_files_reports_overflow_for_huge_memory_or_cpu() {
    let mem_err = RunLimits {
        memory_max_mib: u64::MAX,
        cpu_percent: 0,
        tasks_max: 0,
    }
    .limit_files()
    .expect_err("memory overflow must error");
    assert_eq!(mem_err, LimitFormatError::MemoryOverflow { mib: u64::MAX });

    let cpu_err = RunLimits {
        memory_max_mib: 0,
        cpu_percent: u64::MAX,
        tasks_max: 0,
    }
    .limit_files()
    .expect_err("cpu overflow must error");
    assert_eq!(cpu_err, LimitFormatError::CpuOverflow { percent: u64::MAX });
}

#[test]
fn is_empty_and_needed_controllers_table() {
    let cases: &[(RunLimits, bool, &[Controller], &str)] = &[
        (RunLimits::default(), true, &[], ""),
        (
            RunLimits {
                memory_max_mib: 128,
                cpu_percent: 0,
                tasks_max: 0,
            },
            false,
            &[Controller::Memory],
            "+memory\n",
        ),
        (
            RunLimits {
                memory_max_mib: 0,
                cpu_percent: 100,
                tasks_max: 0,
            },
            false,
            &[Controller::Cpu],
            "+cpu\n",
        ),
        (
            RunLimits {
                memory_max_mib: 0,
                cpu_percent: 0,
                tasks_max: 16,
            },
            false,
            &[Controller::Pids],
            "+pids\n",
        ),
        (
            RunLimits {
                memory_max_mib: 64,
                cpu_percent: 200,
                tasks_max: 32,
            },
            false,
            &[Controller::Memory, Controller::Cpu, Controller::Pids],
            "+memory +cpu +pids\n",
        ),
    ];

    for (limits, expected_empty, expected_controllers, expected_enable) in cases {
        assert_eq!(limits.is_empty(), *expected_empty, "limits={limits:?}");
        let got = limits.needed_controllers();
        assert_eq!(got.as_slice(), *expected_controllers, "limits={limits:?}");
        assert_eq!(Controller::enable_line(&got), *expected_enable, "limits={limits:?}");
    }
}

#[test]
fn check_own_cgroup_table_covers_self_init_and_other_processes() {
    let cases: &[(&[u32], u32, OwnCgroup, Option<&str>)] = &[
        (&[42], 42, OwnCgroup::Owned, None),
        (&[1, 42], 42, OwnCgroup::Owned, None),
        (&[1], 1, OwnCgroup::Owned, None),
        (
            &[1, 42, 100],
            42,
            OwnCgroup::Shared { other_count: 1 },
            Some("the daemon shares its cgroup with 1 other processes"),
        ),
        (
            &[42, 100, 200],
            42,
            OwnCgroup::Shared { other_count: 2 },
            Some("the daemon shares its cgroup with 2 other processes"),
        ),
    ];

    for (pids, self_pid, expected, expected_reason) in cases {
        let got = check_own_cgroup(pids, *self_pid);
        assert_eq!(got, *expected, "pids={pids:?}, self_pid={self_pid}");
        assert_eq!(got.shared_reason().as_deref(), *expected_reason);
    }
}

#[test]
fn run_cgroup_name_is_valid_and_unique_per_run() {
    let task = TaskId::from_str("task-20261218-195314-jzdj").expect("valid task id");
    let run_a = RunId::from_str("run-20261218-195314-aaaa").expect("valid run id");
    let run_b = RunId::from_str("run-20261218-195314-bbbb").expect("valid run id");

    let name_a = run_cgroup_name(&task, &run_a);
    let name_b = run_cgroup_name(&task, &run_b);

    assert_eq!(name_a, "task-20261218-195314-jzdj-run-20261218-195314-aaaa");
    assert_ne!(name_a, name_b);
    assert!(!name_a.contains('/'));
    assert!(!name_a.contains(".."));
    assert!(name_a.is_ascii());
}

#[test]
fn parse_event_files_table_covers_valid_missing_and_unreadable() {
    let memory_events = "low 0\nhigh 2\nmax 5\noom 1\noom_kill 3\noom_group_kill 1\n";
    assert_eq!(parse_memory_oom_kill(memory_events), Ok(3));

    let pids_events = "max 7\n";
    assert_eq!(parse_pids_max_events(pids_events), Ok(7));

    assert_eq!(
        parse_memory_oom_kill("low 0\nhigh 1\n"),
        Err(CgroupParseError::MissingKey { key: "oom_kill" })
    );
    assert_eq!(
        parse_pids_max_events(""),
        Err(CgroupParseError::MissingKey { key: "max" })
    );

    let bad_mem = parse_memory_oom_kill("oom_kill nope\n").expect_err("unreadable value");
    assert!(matches!(
        bad_mem,
        CgroupParseError::InvalidCount {
            key: "oom_kill",
            ref value,
            ..
        } if value == "nope"
    ));

    let bad_pids = parse_pids_max_events("max -1\n").expect_err("negative count");
    assert!(matches!(
        bad_pids,
        CgroupParseError::InvalidCount {
            key: "max",
            ref value,
            ..
        } if value == "-1"
    ));
}

#[test]
fn parse_proc_self_cgroup_and_helpers_table() {
    assert_eq!(parse_proc_self_cgroup("0::/\n"), Ok("/"));
    assert_eq!(
        parse_proc_self_cgroup("12:pids:/legacy\n0::/user.slice/agent.scope\n"),
        Ok("/user.slice/agent.scope")
    );
    assert_eq!(
        parse_proc_self_cgroup("12:pids:/legacy\n"),
        Err(CgroupParseError::MissingUnifiedEntry)
    );
    assert_eq!(
        parse_proc_self_cgroup("0::relative/path\n"),
        Err(CgroupParseError::InvalidCgroupPath {
            path: "relative/path".to_owned(),
        })
    );
    assert_eq!(
        parse_proc_self_cgroup("0::/a/../b\n"),
        Err(CgroupParseError::InvalidCgroupPath {
            path: "/a/../b".to_owned(),
        })
    );

    assert_eq!(parse_cgroup_procs("1\n42\n\n"), Ok(vec![1, 42]));
    assert!(matches!(
        parse_cgroup_procs("1\nnotapid\n"),
        Err(CgroupParseError::InvalidPid { ref raw, .. }) if raw == "notapid"
    ));

    assert_eq!(
        missing_controllers(
            "cpuset cpu io memory pids",
            &[Controller::Memory, Controller::Cpu, Controller::Pids],
        ),
        Vec::<Controller>::new()
    );
    assert_eq!(
        missing_controllers("cpu pids\n", &[Controller::Memory, Controller::Cpu, Controller::Pids],),
        vec![Controller::Memory]
    );

    assert_eq!(parse_cgroup_populated("populated 0\nfrozen 0\n"), Ok(false));
    assert_eq!(parse_cgroup_populated("populated 1\nfrozen 0\n"), Ok(true));
    assert_eq!(
        parse_cgroup_populated("frozen 0\n"),
        Err(CgroupParseError::MissingKey { key: "populated" })
    );
    assert_eq!(
        parse_cgroup_populated("populated maybe\n"),
        Err(CgroupParseError::InvalidPopulated {
            value: "maybe".to_owned(),
        })
    );
}
