//! Tests for `[limits] run_*` configuration keys, `RunLimits::summary`, and cgroup `LogEvent` variants.

use agent_core::cgroup::RunLimits;
use agent_core::config::Config;
use agent_core::log::{LogEvent, LogLevel};

#[test]
fn limits_run_keys_default_to_zero_and_empty_run_limits() {
    let cfg = Config::from_toml_str("").expect("empty config parses");
    assert_eq!(cfg.limits().run_memory_max_mib, 0);
    assert_eq!(cfg.limits().run_cpu_percent, 0);
    assert_eq!(cfg.limits().run_tasks_max, 0);
    assert_eq!(cfg.limits().run_limits(), RunLimits::default());
    assert!(cfg.limits().run_limits().is_empty());
}

#[test]
fn limits_run_keys_parse_into_run_limits() {
    let toml = r"
[limits]
run_memory_max_mib = 2048
run_cpu_percent = 400
run_tasks_max = 64
";
    let cfg = Config::from_toml_str(toml).expect("config with run_* limits parses");
    assert_eq!(
        cfg.limits().run_limits(),
        RunLimits {
            memory_max_mib: 2048,
            cpu_percent: 400,
            tasks_max: 64,
        }
    );
}

#[test]
fn run_limits_summary_formats_none_and_active_limits() {
    let cases = [
        (RunLimits::default(), "none"),
        (
            RunLimits {
                memory_max_mib: 512,
                cpu_percent: 0,
                tasks_max: 0,
            },
            "memory=512 MiB",
        ),
        (
            RunLimits {
                memory_max_mib: 0,
                cpu_percent: 150,
                tasks_max: 0,
            },
            "cpu=150%",
        ),
        (
            RunLimits {
                memory_max_mib: 0,
                cpu_percent: 0,
                tasks_max: 32,
            },
            "tasks=32",
        ),
        (
            RunLimits {
                memory_max_mib: 4096,
                cpu_percent: 200,
                tasks_max: 128,
            },
            "memory=4096 MiB, cpu=200%, tasks=128",
        ),
    ];
    for (limits, expected) in cases {
        assert_eq!(limits.summary(), expected);
    }
}

#[test]
fn cgroup_log_events_have_expected_names_and_levels() {
    let cases = [
        (LogEvent::RunLimitsApplied, "run_limits_applied", LogLevel::Info),
        (LogEvent::RunLimitsNotApplied, "run_limits_not_applied", LogLevel::Warn),
        (LogEvent::RunCgroupFailed, "run_cgroup_failed", LogLevel::Warn),
    ];
    for (event, name, level) in cases {
        assert_eq!(event.as_str(), name);
        assert_eq!(event.level(), level);
    }
}

#[test]
fn limits_run_keys_reject_overflowing_memory_and_cpu_values() {
    let mem_overflow = "[limits]\nrun_memory_max_mib = 17592186044416\n";
    let mem_err = Config::from_toml_str(mem_overflow).expect_err("overflowing run_memory_max_mib must be rejected");
    assert!(
        matches!(mem_err, agent_core::config::ConfigError::Parse(_)),
        "expected ConfigError::Parse, got {mem_err:?}"
    );

    let cpu_overflow = "[limits]\nrun_cpu_percent = 18446744073709552\n";
    let cpu_err = Config::from_toml_str(cpu_overflow).expect_err("overflowing run_cpu_percent must be rejected");
    assert!(
        matches!(cpu_err, agent_core::config::ConfigError::Parse(_)),
        "expected ConfigError::Parse, got {cpu_err:?}"
    );
}
