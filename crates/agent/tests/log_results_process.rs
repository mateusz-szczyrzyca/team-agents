//! `agent log` tells how a call ended: a command's exit code, also 0, the first line of a failure, a call of a CLI that
//! records no code as ok or failed, and a call that never ended as started alone; `--full` cuts nothing. The story of a
//! round tells the same results, and `--json` of a round carries them as fields.

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::path::Path;
    use std::process::{Command, Output};
    use std::time::Duration;

    use agent_core::cli::{ActivityEvent, CallOutcome, CallResult};
    use agent_core::history::{
        AgentIdentity, MaxTextBytes, Record, RoundOpening, RoundSubject, RunChanges, RunStart, RunWhy, Step, TeamStart,
    };
    use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::Timestamp;
    use agent_runtime::history::{HistoryDb, Store};

    /// When `second` is, after 12:50:00 UTC.
    fn at(second: u32) -> Timestamp {
        format!("2026-11-21T12:50:{second:02}Z")
            .parse()
            .expect("a literal time is valid")
    }

    /// The run of the history.
    fn run_id() -> RunId {
        "run-20261121-132909-0001".parse().expect("a literal id is valid")
    }

    /// The team of the history.
    fn team() -> TeamId {
        "team-20261121-132909-4qem".parse().expect("a literal id is valid")
    }

    /// The round of the history.
    fn round() -> RoundId {
        "round-20261121-132909-q1w2".parse().expect("a literal id is valid")
    }

    /// The step `number` of the run, with `event`.
    fn step(number: u32, event: ActivityEvent) -> Record {
        Record::Step(Box::new(Step {
            run: run_id(),
            number: NonZeroU32::new(number).expect("a step number starts at one"),
            at: at(2 + number),
            event,
        }))
    }

    /// The end of the call at step `call` as `outcome` with `exit_code`.
    fn ended(
        call: u32,
        label: &str,
        outcome: CallOutcome,
        exit_code: Option<i64>,
        failure: Option<&str>,
    ) -> ActivityEvent {
        ActivityEvent::Ended {
            call: NonZeroU32::new(call).expect("a step number starts at one"),
            label: label.to_owned(),
            result: CallResult {
                outcome,
                exit_code,
                duration: Some(Duration::from_millis(1500)),
                failure: failure.map(str::to_owned),
            },
        }
    }

    /// A history of one run of `cli` with `events` as its steps, in a round that is told.
    fn history(home: &Path, cli: CliKind, events: Vec<ActivityEvent>) {
        let mut db = HistoryDb::open(&home.join("history.db"), MaxTextBytes::default()).expect("a history opens");
        let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
        let mut records = vec![
            Record::Team(Box::new(TeamStart {
                team: team(),
                at: at(0),
                repo: "example".to_owned(),
                base_branch: "main".parse().expect("a literal branch is valid"),
                merge: agent_core::state::MergeMode::NoMerge,
                task_list: String::new(),
                plan: Vec::new(),
            })),
            Record::Round(Box::new(RoundOpening {
                round: round(),
                team: team(),
                at: at(0),
                subject: RoundSubject::Brief("results".to_owned()),
            })),
            Record::Run(Box::new(RunStart {
                run: run_id(),
                team: team(),
                task,
                at: at(1),
                agent: AgentIdentity {
                    name: "dev-1".to_owned(),
                    tier: Tier::Normal,
                    cli,
                    model: None,
                },
                role: Role::Solo,
                rounds: vec![round()],
                why: RunWhy::FirstRun,
                prompt: String::new(),
                worktree: "/home/example/worktrees/example/task"
                    .parse()
                    .expect("a literal path is valid"),
                branch: "agents/example/task".parse().expect("a literal branch is valid"),
                session: None,
            })),
        ];
        for (index, event) in (1_u32..).zip(events) {
            records.push(step(index, event));
        }
        records.push(Record::Changes(Box::new(RunChanges {
            run: run_id(),
            head_before: None,
            head_after: None,
            commits: Vec::new(),
            files: Vec::new(),
            uncommitted: Vec::new(),
        })));
        db.write(&records).expect("the run is written");
    }

    /// Runs `agent log` with `args` in `home`.
    fn log(home: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agent"))
            .env_clear()
            .env("TZ", "UTC")
            .env("AGENTS_HOME", home)
            .arg("log")
            .args(args)
            .output()
            .expect("agent log runs")
    }

    /// The text of a successful `agent log`.
    fn text(home: &Path, args: &[&str]) -> String {
        let output = log(home, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("the text is UTF-8")
    }

    /// The steps of the first run of a command, a failed command and a call of a CLI that records no code.
    fn events() -> Vec<ActivityEvent> {
        vec![
            ActivityEvent::Command("cargo test".to_owned()),
            ended(1, "command: cargo test", CallOutcome::Ok, Some(0), None),
            ActivityEvent::Command("cargo build".to_owned()),
            ended(
                3,
                "command: cargo build",
                CallOutcome::Failed,
                Some(101),
                Some("error: boom"),
            ),
            ActivityEvent::ToolCall {
                name: "Read".to_owned(),
                summary: "/w/a.rs".to_owned(),
            },
            ended(
                5,
                "tool call: Read /w/a.rs",
                CallOutcome::Failed,
                None,
                Some("not found"),
            ),
            ActivityEvent::Command("sleep 1000".to_owned()),
        ]
    }

    #[test]
    fn a_task_tells_the_exit_code_of_a_command_also_zero_and_a_call_that_never_ended_as_started() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        history(dir.path(), CliKind::Codex, events());

        let found = text(dir.path(), &["--task", "task-20261121-132909-0001"]);

        let expected = [
            "2026-11-21 12:50:03 #1 command: cargo test\n",
            "2026-11-21 12:50:04 result: exit 0 in 1.5s — #1 command: cargo test\n",
            "2026-11-21 12:50:06 result: failed, exit 101 in 1.5s: error: boom — #3 command: cargo build\n",
            "2026-11-21 12:50:08 result: failed in 1.5s: not found — #5 tool call: Read /w/a.rs\n",
            "2026-11-21 12:50:09 #7 command: sleep 1000\n",
        ];
        for line in expected {
            assert!(found.contains(line), "{line:?} is not in\n{found}");
        }
        assert!(!found.contains("exit 1000"), "{found}");
    }

    #[test]
    fn grep_finds_a_result_by_its_exit_code_or_its_word() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        history(dir.path(), CliKind::Codex, events());

        let code = text(
            dir.path(),
            &["--task", "task-20261121-132909-0001", "--grep", "exit 101"],
        );
        let failed = text(dir.path(), &["--task", "task-20261121-132909-0001", "--grep", "failed"]);

        assert!(code.contains("result: failed, exit 101 in 1.5s: error: boom"), "{code}");
        assert!(failed.contains("result: failed in 1.5s: not found"), "{failed}");
        assert!(!code.contains("exit 0"), "{code}");
    }

    #[test]
    fn reminders_alone_refuses_full() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        history(dir.path(), CliKind::Codex, events());

        let alone = log(dir.path(), &["--reminders"]);
        let with_full = log(dir.path(), &["--reminders", "--full"]);

        assert_eq!(alone.status.code(), Some(0));
        assert_eq!(with_full.status.code(), Some(1));
    }

    #[test]
    fn a_round_tells_the_same_results() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        history(dir.path(), CliKind::Claude, events());

        let found = text(dir.path(), &["--round", "round-20261121-132909-q1w2"]);

        assert!(
            found.contains("result: exit 0 in 1.5s — #1 command: cargo test\n"),
            "{found}"
        );
        assert!(
            found.contains("result: failed, exit 101 in 1.5s: error: boom — #3 command: cargo build\n"),
            "{found}"
        );
        assert!(
            found.contains("result: failed in 1.5s: not found — #5 tool call: Read /w/a.rs\n"),
            "{found}"
        );
    }

    #[test]
    fn the_json_of_a_round_carries_the_exit_code_as_a_field() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        history(dir.path(), CliKind::Codex, events());

        let found = text(dir.path(), &["--round", "round-20261121-132909-q1w2", "--json"]);

        let results: Vec<serde_json::Value> = found
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a JSON line"))
            .filter(|record| record["kind"] == "step" && record["record"]["event"]["kind"] == "result")
            .map(|record| record["record"]["event"].clone())
            .collect();
        assert_eq!(results.len(), 3, "{found}");
        assert!(
            results
                .iter()
                .any(|event| event["exit_code"] == 101 && event["outcome"] == "failed"),
            "no result with exit code 101 in\n{found}"
        );
    }

    #[test]
    fn full_prints_a_command_of_three_thousand_characters_whole_and_without_it_the_cut_is_marked() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let command = format!("echo {}", "x".repeat(2995));
        history(
            dir.path(),
            CliKind::Claude,
            vec![ActivityEvent::Command(command.clone())],
        );

        let cut = text(dir.path(), &["--task", "task-20261121-132909-0001"]);
        let whole = text(dir.path(), &["--task", "task-20261121-132909-0001", "--full"]);

        assert!(cut.contains("… (1000 characters left out)\n"), "{cut}");
        assert!(
            whole.contains(&format!("command: {command}\n")),
            "the command is not whole"
        );
        assert!(!whole.contains("characters left out"));
    }

    #[test]
    fn a_masked_value_inside_a_long_command_is_masked_with_the_flag_and_without_it() {
        use agent_core::config::Secrets;
        use agent_runtime::history::{History, Setup, TracingReporter};
        use std::num::NonZeroUsize;
        use std::sync::Arc;

        let dir = tempfile::tempdir().expect("a temporary directory");
        let secret = "sk-0123456789abcdefghij";
        let command = format!("curl {}{secret}{}", "a".repeat(2000), "b".repeat(1000));
        let secrets = Secrets::parse(&format!("github_token = '{secret}'"), 0o600).expect("secrets parse");
        let db = HistoryDb::open(&dir.path().join("history.db"), MaxTextBytes::default()).expect("a history opens");
        let started = History::start_with_secrets(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(64).expect("a literal is not zero"),
            },
            secrets,
        )
        .expect("the history starts");
        started.history.record(Record::Team(Box::new(TeamStart {
            team: team(),
            at: at(0),
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: agent_core::state::MergeMode::NoMerge,
            task_list: String::new(),
            plan: Vec::new(),
        })));
        started.history.record(Record::Run(Box::new(RunStart {
            run: run_id(),
            team: team(),
            task: "task-20261121-132909-0001".parse().expect("a literal id is valid"),
            at: at(1),
            agent: AgentIdentity {
                name: "dev-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: String::new(),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })));
        started.history.record(step(1, ActivityEvent::Command(command.clone())));
        started.writer.close().expect("the writer closes");

        let cut = text(dir.path(), &["--task", "task-20261121-132909-0001"]);
        let whole = text(dir.path(), &["--task", "task-20261121-132909-0001", "--full"]);

        assert!(!cut.contains(secret) && !whole.contains(secret), "{cut}\n{whole}");
        assert!(!cut.contains("sk-0123456"), "{cut}");
        assert!(!whole.contains("sk-0123456"), "{whole}");
        assert!(cut.contains("characters left out)"), "{cut}");
        assert!(
            whole.contains(&format!("command: {}", command.replace(secret, "[REDACTED]"))),
            "the masked command is not whole"
        );
    }
}
