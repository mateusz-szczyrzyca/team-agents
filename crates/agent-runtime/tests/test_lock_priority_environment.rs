//! The machine's test-lock priority (`TEST_LOCK_PRIORITY`) reaches a child only when its spec sets it: a supervisor
//! that inherited the variable from the daemon's environment does not pass it on.

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::str::FromStr;
    use std::time::Duration;

    use agent_core::config::{AbsolutePath, EnvName, Program};
    use agent_runtime::process::{ExitReport, ProcessSpec, Supervisor};

    /// The variable of the gate command that ranks it in the machine's test-lock line.
    const VARIABLE: &str = "TEST_LOCK_PRIORITY";

    /// What a child prints for an unset variable.
    const UNSET: &str = "unset";

    /// Runs `sh -c` with `env` in its spec and returns what it printed for [`VARIABLE`], or [`UNSET`].
    async fn value_seen_by_child(env: BTreeMap<EnvName, String>) -> String {
        let dir = tempfile::tempdir().unwrap();
        let spec = ProcessSpec {
            program: Program::from_str("sh").unwrap(),
            args: vec![
                "-c".to_owned(),
                format!("printf '%s' \"${{{VARIABLE}-{UNSET}}}\""),
            ],
            env,
            working_dir: AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap(),
            stdout_file: dir.path().join("out"),
            stderr_file: dir.path().join("err"),
        };
        let mut process = Supervisor::new(NonZeroUsize::MIN).spawn(&spec).await.unwrap();
        let report = tokio::time::timeout(Duration::from_secs(30), process.wait())
            .await
            .expect("the child ends")
            .unwrap();
        assert_eq!(report, ExitReport::Exited { code: 0 }, "the child exits with success");
        std::fs::read_to_string(dir.path().join("out")).unwrap()
    }

    // Rule: a child gets the variable only from its own spec: a value the supervisor inherited does not reach a child
    // whose spec does not set it, so a gate with no rank is not ranked by the daemon's environment.
    #[tokio::test]
    async fn an_inherited_test_lock_priority_does_not_reach_a_child_whose_spec_does_not_set_it() {
        assert_eq!(value_seen_by_child(BTreeMap::new()).await, UNSET);
    }

    // Rule: a value the spec sets is the one the child gets, also when the supervisor inherited another one.
    #[tokio::test]
    async fn a_test_lock_priority_the_spec_sets_is_the_one_the_child_gets() {
        let env = BTreeMap::from([(EnvName::from_str(VARIABLE).unwrap(), "member".to_owned())]);

        assert_eq!(value_seen_by_child(env).await, "member");
    }

    /// Runs `test` of this file in a process of its own whose environment holds `TEST_LOCK_PRIORITY=merge`, as a
    /// daemon started from a shell that has the variable would; returns what the test harness printed.
    fn rerun_with_an_inherited_priority(test: &str) -> String {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("tests::{test}"), "--test-threads", "1"])
            .env(VARIABLE, "merge")
            .output()
            .unwrap();
        let printed = format!(
            "{}{}",
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap()
        );
        assert!(output.status.success(), "{printed}");
        printed
    }

    // Rule: the daemon's inherited value never reaches a child (see the first test); this reruns both tests in a
    // process that has it.
    #[test]
    fn a_test_lock_priority_the_daemon_inherited_does_not_reach_a_child_it_did_not_give_one() {
        for test in [
            "an_inherited_test_lock_priority_does_not_reach_a_child_whose_spec_does_not_set_it",
            "a_test_lock_priority_the_spec_sets_is_the_one_the_child_gets",
        ] {
            let printed = rerun_with_an_inherited_priority(test);

            assert!(printed.contains("test result: ok. 1 passed"), "{test}: {printed}");
        }
    }
}
