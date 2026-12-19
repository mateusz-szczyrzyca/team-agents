//! Table tests for `run_limit_hit`, `RunLimitHit::message`, and `HarnessPrompt::NoticeRunLimitHit`.

#[cfg(test)]
mod cgroup_limit_hit {
    use agent_core::cgroup::{RunCgroupEvents, RunLimitHit, RunLimits, run_limit_hit};
    use agent_core::decide::outcome::ExitStatus;
    use agent_core::prompt::HarnessPrompt;

    #[test]
    fn run_limit_hit_decision_table() {
        let with_both = RunLimits {
            memory_max_mib: 64,
            cpu_percent: 0,
            tasks_max: 32,
        };
        let no_limits = RunLimits::default();

        let cases = [
            (
                "signal with oom_kill up gives memory cause",
                ExitStatus::Signal,
                Some(RunCgroupEvents {
                    oom_kill: Some(1),
                    pids_max: Some(0),
                }),
                with_both,
                Some(RunLimitHit::Memory { limit_mib: 64 }),
                Some("the run went over its memory limit of 64 MiB"),
            ),
            (
                "signal with oom_kill unchanged gives today's text",
                ExitStatus::Signal,
                Some(RunCgroupEvents {
                    oom_kill: Some(0),
                    pids_max: Some(0),
                }),
                with_both,
                None,
                None,
            ),
            (
                "clean exit with pids max up gives process-limit cause",
                ExitStatus::Code(0),
                Some(RunCgroupEvents {
                    oom_kill: Some(0),
                    pids_max: Some(1),
                }),
                with_both,
                Some(RunLimitHit::Processes { limit_tasks: 32 }),
                Some("the run reached its limit of 32 processes"),
            ),
            (
                "clean exit with oom_kill up is not reported as memory kill",
                ExitStatus::Code(0),
                Some(RunCgroupEvents {
                    oom_kill: Some(1),
                    pids_max: Some(0),
                }),
                with_both,
                None,
                None,
            ),
            (
                "signal with both oom_kill and pids max prefers memory cause",
                ExitStatus::Signal,
                Some(RunCgroupEvents {
                    oom_kill: Some(2),
                    pids_max: Some(3),
                }),
                with_both,
                Some(RunLimitHit::Memory { limit_mib: 64 }),
                Some("the run went over its memory limit of 64 MiB"),
            ),
            (
                "unreadable event files give today's text",
                ExitStatus::Signal,
                Some(RunCgroupEvents {
                    oom_kill: None,
                    pids_max: None,
                }),
                with_both,
                None,
                None,
            ),
            (
                "missing events give today's text",
                ExitStatus::Signal,
                None,
                with_both,
                None,
                None,
            ),
            (
                "no limits set gives today's text even with non-zero counts",
                ExitStatus::Signal,
                Some(RunCgroupEvents {
                    oom_kill: Some(1),
                    pids_max: Some(1),
                }),
                no_limits,
                None,
                None,
            ),
        ];

        for (label, exit, events, limits, expected_hit, expected_message) in cases {
            let hit = run_limit_hit(exit, events, limits);
            assert_eq!(hit, expected_hit, "case: {label}");
            let message = hit.map(RunLimitHit::message);
            assert_eq!(message.as_deref(), expected_message, "message case: {label}");
        }
    }

    #[test]
    fn notice_run_limit_hit_catalog_entry_names_template_and_variables() {
        let spec = HarnessPrompt::NoticeRunLimitHit.spec();
        assert_eq!(spec.path(), "harness/run/notice-run-limit-hit.md");
        assert_eq!(spec.variables(), &["agent", "task", "reason"]);
    }
}
