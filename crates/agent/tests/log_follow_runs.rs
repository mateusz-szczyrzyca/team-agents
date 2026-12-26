//! `agent log --follow` of a task whose runs are made by the run engine, with the recorded streams of the four CLIs
//! replayed by `crates/agent-runtime/tests/fixtures/run/fake-recorded.sh`: each call is printed, then how it ended;
//! a call that never ends is printed alone and the end of the run says so; a restart of the history writer between a
//! call and its result loses and repeats nothing.

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader};
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::str::FromStr;
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use agent_core::cli::{ActivityEvent, McpServerKind, RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy, TeamStart};
    use agent_core::ids::{BranchName, Clock, RunId, TaskId, TeamId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::{MergeMode, Timestamp};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::history::{History, HistoryDb, Reader, Setup, Started, TracingReporter};
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// How long a test waits for a line of the follow.
    const WAIT: Duration = Duration::from_secs(20);

    /// The time of the clock of every test.
    const NOW: &str = "2026-11-12T10:00:00Z";

    /// A session ID.
    const SESSION: &str = "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07";

    /// The task of every test.
    const TASK: &str = "task-20261112-100000-t1t1";

    /// A clock that stands still.
    struct FixedClock(UtcDateTime);

    impl Clock for FixedClock {
        fn now(&self) -> UtcDateTime {
            self.0
        }
    }

    /// A child process that is killed and waited for when the guard is dropped.
    struct Reaped(Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            if self.0.kill().is_ok() {
                // A child that was killed is waited for; a failure to wait leaves nothing to do in a drop.
                if let Err(error) = self.0.wait() {
                    eprintln!("the follow was not reaped: {error}");
                }
            }
        }
    }

    /// A `agent log --follow` of the task of the tests in `home`.
    struct Follower {
        /// The command, killed when the follower is dropped.
        _child: Reaped,
        /// Its lines, as it prints them.
        lines: Receiver<String>,
    }

    impl Follower {
        /// Starts the follow in `home`.
        fn start(home: &Path) -> Self {
            let mut child = Reaped(
                Command::new(env!("CARGO_BIN_EXE_agent"))
                    .env_clear()
                    .env("AGENTS_HOME", home)
                    .env("TZ", "UTC")
                    .args(["log", "--follow", "--task", TASK, "-n", "1000"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("agent log follows"),
            );
            let stdout = child.0.stdout.take().expect("the following has output");
            let (sender, lines) = channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    match line {
                        Ok(line) => {
                            if sender.send(line).is_err() {
                                return;
                            }
                        }
                        Err(_) => return,
                    }
                }
            });
            Self { _child: child, lines }
        }

        /// The lines the follow prints until `done` says that the lines so far are enough.
        fn lines_until(&self, done: impl Fn(&[String]) -> bool) -> Vec<String> {
            let mut found = Vec::new();
            while !done(&found) {
                found.push(self.lines.recv_timeout(WAIT).expect("the following prints a line"));
            }
            found
        }
    }

    /// The path of `path` as an absolute one.
    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("a UTF-8 path")).expect("an absolute path")
    }

    /// The time of the tests.
    fn now() -> Timestamp {
        Timestamp::from_str(NOW).expect("a literal time")
    }

    /// Runs real git for the setup of a test.
    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The key of `[binaries]` and the name of the CLI that make the engine start the stand-in as `cli`.
    fn cli_name(cli: CliKind) -> (&'static str, &'static str) {
        match cli {
            CliKind::Claude => ("claude", "claude"),
            CliKind::Codex => ("codex", "codex"),
            CliKind::Gemini => ("gemini", "agy"),
            CliKind::Opencode => ("opencode", "opencode"),
        }
    }

    /// The history of `home` with a writer, as the daemon starts it.
    fn open_history(home: &Home) -> Started {
        let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).expect("the history opens");
        History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: NonZeroUsize::new(1024).expect("a literal is not zero"),
            },
        )
        .expect("the writer starts")
    }

    /// Records the team of every test, which the runs belong to.
    fn record_team(history: &History) {
        history.record(Record::Team(Box::new(TeamStart {
            team: TeamId::from_str("team-20261112-100000-t0t0").expect("a literal ID"),
            at: now(),
            repo: "example".to_owned(),
            base_branch: BranchName::from_str("main").expect("a literal branch"),
            merge: MergeMode::NoMerge,
            task_list: String::new(),
            plan: Vec::new(),
        })));
    }

    /// Records the start of the run `run` of `cli`, which is all a follow needs to know of the run.
    fn record_start(history: &History, run: &RunId, cli: CliKind, worktree: &Path) {
        history.record(Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: TeamId::from_str("team-20261112-100000-t0t0").expect("a literal ID"),
            task: TaskId::from_str(TASK).expect("a literal ID"),
            at: now(),
            agent: AgentIdentity {
                name: "agent-1".to_owned(),
                tier: Tier::Normal,
                cli,
                model: None,
            },
            role: Role::Solo,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: "Do the item.".to_owned(),
            worktree: abs(worktree),
            branch: BranchName::from_str("main").expect("a literal branch"),
            session: None,
        })));
    }

    /// Plays the run `run` of `cli` that replays `stream` through the engine, recorded in `history`.
    async fn play(home: &Home, history: &History, cli: CliKind, stream: &str, run: &RunId) {
        let store = Arc::new(StateStore::open(home.clone()).await.expect("the state opens"));
        let (kind, binary_key) = cli_name(cli);
        let binary = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-recorded.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let config = Config::from_toml_str(&format!(
            "[agents.agent-1]\ncli = \"{kind}\"\n[tiers]\nnormal = [\"agent-1\"]\n[binaries]\n{binary_key} = \"{binary}\"\n"
        ))
        .expect("the configuration reads");
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .expect("the prompts load");
        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(Secrets::parse("", 0o600).expect("no secrets")),
            supervisor: Supervisor::new(NonZeroUsize::new(4).expect("a literal is not zero")),
            clock: SharedClock::new(FixedClock(now().as_utc())),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: abs(Path::new("/opt/bin")),
        })
        .with_history(history.clone());
        let worktree = tempfile::tempdir().expect("a temporary directory");
        git(worktree.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(worktree.path().join("README.md"), "hello\n").expect("a file");
        git(worktree.path(), &["add", "README.md"]);
        git(worktree.path(), &["commit", "-q", "-m", "first"]);
        std::fs::write(worktree.path().join(".git/info/exclude"), ".fake-*\n").expect("an exclude file");
        std::fs::write(worktree.path().join(".fake-scenario"), stream).expect("a scenario");
        record_start(history, run, cli, worktree.path());
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: TaskId::from_str(TASK).expect("a literal ID"),
            run: run.clone(),
            cli,
            model: None,
            extra_args: CliArgs::try_from(Vec::<String>::new()).expect("no arguments"),
            mode: RunMode::New {
                session_id: SessionId::from_str(SESSION).expect("a literal session"),
            },
            prompt: "Do the item.".to_owned(),
            working_dir: abs(worktree.path()),
            identity: CommitIdentity::new("agent-1 (agent)".to_owned(), "agents@example.com".to_owned(), None),
            mcp_servers: BTreeMap::<McpServerKind, agent_core::config::CommandLine>::new(),
            context: None,
            output: None,
        };
        engine
            .run(job, &CancellationToken::new())
            .await
            .expect("the run is made");
        history.flush();
    }

    /// The run `n` of the tests.
    fn run_id(n: u32) -> RunId {
        RunId::from_str(&format!("run-20261112-100001-r1r{n}")).expect("a literal ID")
    }

    /// The number of steps of `run` that are `Ended` results, as the history holds them.
    fn results_in(home: &Home, run: &RunId) -> usize {
        Reader::open(&home.history_file())
            .expect("the history reads")
            .steps(run)
            .expect("the steps read")
            .iter()
            .filter(|step| matches!(step.value.event, ActivityEvent::Ended { .. }))
            .count()
    }

    /// Whether `line` is the result of a call.
    fn is_result(line: &str) -> bool {
        line.splitn(3, ' ')
            .nth(2)
            .is_some_and(|text| text.starts_with("result: "))
    }

    /// What a result line tells of how its call ended, before the call it names.
    fn outcome_of(line: &str) -> &str {
        line.rsplit_once(" — #").map_or(line, |(outcome, _)| outcome)
    }

    /// The number `N` of the `#N` of a result line, after its dash.
    fn call_of(line: &str) -> &str {
        let (_, call) = line.rsplit_once(" — #").expect("a result names its call");
        call.split_whitespace().next().expect("a number follows #")
    }

    /// Starts a follow of an empty task of `home` and plays `stream` of `cli` as the run `n`; returns the lines the
    /// follow prints for every result the history holds.
    async fn follow_a_run(cli: CliKind, stream: &str) -> Vec<String> {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let home = Home::new(&abs(dir.path()));
        let started = open_history(&home);
        let run = run_id(1);
        record_team(&started.history);
        record_start(&started.history, &run, cli, dir.path());
        started.history.flush();
        let follower = Follower::start(dir.path());

        play(&home, &started.history, cli, stream, &run).await;
        let expected = results_in(&home, &run);
        assert!(expected > 0, "{stream} records no result");
        let lines = follower.lines_until(|lines| lines.iter().filter(|line| is_result(line)).count() >= expected);
        started.writer.close().expect("the writer closes");
        lines
    }

    #[tokio::test]
    async fn a_follow_of_a_codex_run_prints_each_call_and_then_its_exit_code() {
        let lines = follow_a_run(CliKind::Codex, "codex/done.jsonl").await;

        let results: Vec<&String> = lines.iter().filter(|line| is_result(line)).collect();
        assert!(results.iter().any(|line| line.contains("result: exit 0")), "{lines:?}");
        for result in results {
            let call = format!(" #{} ", call_of(result));
            let at_result = lines
                .iter()
                .position(|line| line == result)
                .expect("the result is printed");
            let at_call = lines
                .iter()
                .position(|line| !is_result(line) && line.contains(&call))
                .expect("the call of a result is printed");
            assert!(at_call < at_result, "{lines:?}");
        }
    }

    #[tokio::test]
    async fn a_follow_of_a_run_of_a_cli_that_records_no_code_never_shows_one() {
        for (cli, stream) in [
            (CliKind::Opencode, "opencode/tools.jsonl"),
            (CliKind::Gemini, "agy/done.jsonl"),
        ] {
            let lines = follow_a_run(cli, stream).await;

            let results: Vec<&String> = lines.iter().filter(|line| is_result(line)).collect();
            assert!(!results.is_empty(), "{cli:?}: {lines:?}");
            assert!(
                results.iter().all(|line| !outcome_of(line).contains("exit")),
                "{cli:?} shows a code it did not record: {results:?}"
            );
            assert!(
                results
                    .iter()
                    .all(|line| line.contains("result: ok") || line.contains("result: failed")),
                "{cli:?}: {results:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_follow_of_a_claude_run_prints_the_end_of_its_tool_calls() {
        let lines = follow_a_run(CliKind::Claude, "claude/done.jsonl").await;

        let results: Vec<&String> = lines.iter().filter(|line| is_result(line)).collect();
        assert!(!results.is_empty(), "{lines:?}");
        assert!(
            results.iter().all(|line| !outcome_of(line).contains("exit")),
            "{results:?}"
        );
    }

    #[tokio::test]
    async fn a_call_that_never_ends_is_printed_started_and_the_end_of_the_run_says_so() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let home = Home::new(&abs(dir.path()));
        let started = open_history(&home);
        let run = run_id(2);
        record_team(&started.history);
        record_start(&started.history, &run, CliKind::Codex, dir.path());
        started.history.flush();
        let follower = Follower::start(dir.path());

        play(&home, &started.history, CliKind::Codex, "codex/unfinished.jsonl", &run).await;
        let lines = follower.lines_until(|lines| lines.iter().any(|line| line.contains("never ended")));
        started.writer.close().expect("the writer closes");

        assert!(lines.iter().any(|line| line.contains("command: ")), "{lines:?}");
        assert!(lines.iter().all(|line| !is_result(line)), "{lines:?}");
    }

    #[tokio::test]
    async fn a_restart_of_the_history_writer_between_a_call_and_its_result_loses_and_repeats_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let home = Home::new(&abs(dir.path()));
        let first = open_history(&home);
        record_team(&first.history);
        record_start(&first.history, &run_id(3), CliKind::Codex, dir.path());
        first.history.flush();
        let follower = Follower::start(dir.path());
        let mut printed = Vec::new();

        play(
            &home,
            &first.history,
            CliKind::Codex,
            "codex/unfinished.jsonl",
            &run_id(3),
        )
        .await;
        printed.extend(follower.lines_until(|lines| lines.iter().any(|line| line.contains("never ended"))));
        first.writer.close().expect("the writer closes");
        let second = open_history(&home);
        play(&home, &second.history, CliKind::Codex, "codex/done.jsonl", &run_id(4)).await;
        let told = Command::new(env!("CARGO_BIN_EXE_agent"))
            .env_clear()
            .env("AGENTS_HOME", dir.path())
            .env("TZ", "UTC")
            .args(["log", "--task", TASK, "-n", "1000"])
            .output()
            .expect("agent log runs");
        assert!(told.status.success(), "{}", String::from_utf8_lossy(&told.stderr));
        let told = String::from_utf8(told.stdout).expect("UTF-8 output");
        let told: Vec<String> = told.lines().map(str::to_owned).collect();
        // The follow ends its lines with the last result: what the history tells after it is the end of the run.
        let last_result = told
            .iter()
            .rposition(|line| is_result(line))
            .expect("the second run has results");
        printed.extend(follower.lines_until(|lines| printed.len() + lines.len() > last_result));
        second.writer.close().expect("the writer closes");

        assert_eq!(printed, told[..=last_result], "the follow lost or repeated a line");
    }

    #[tokio::test]
    async fn the_end_of_a_call_that_a_cut_run_left_open_is_told_once_by_the_run_that_follows() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let home = Home::new(&abs(dir.path()));
        let first = open_history(&home);
        record_team(&first.history);
        record_start(&first.history, &run_id(5), CliKind::Codex, dir.path());
        first.history.flush();
        let follower = Follower::start(dir.path());

        play(
            &home,
            &first.history,
            CliKind::Codex,
            "codex/unfinished.jsonl",
            &run_id(5),
        )
        .await;
        let mut printed = follower.lines_until(|lines| lines.iter().any(|line| line.contains("never ended")));
        first.writer.close().expect("the writer closes");
        let second = open_history(&home);
        // The run that follows the cut one is told the end of the call twice, as a replayed stream does.
        play(
            &home,
            &second.history,
            CliKind::Codex,
            "codex/resumed-end.jsonl",
            &run_id(6),
        )
        .await;
        printed.extend(follower.lines_until(|lines| lines.iter().any(|line| is_result(line))));
        second.writer.close().expect("the writer closes");

        // The follow stops at the first result it prints; the history holds all the run recorded.
        assert_eq!(results_in(&home, &run_id(6)), 1, "the end is lost or repeated");

        let results: Vec<&String> = printed.iter().filter(|line| is_result(line)).collect();
        assert_eq!(results.len(), 1, "the end is lost or repeated: {printed:?}");
        assert!(results[0].contains("result: exit 0"), "{printed:?}");
        let calls = printed
            .iter()
            .filter(|line| !is_result(line) && line.contains("command: "))
            .count();
        assert_eq!(
            calls, 2,
            "one call of the cut run and one told with its end: {printed:?}"
        );
    }
}
