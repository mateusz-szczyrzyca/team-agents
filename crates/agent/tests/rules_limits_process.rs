//! Process tests for repository rules read by the daemon and run launcher: `max_turns`, `[restart] session` and
//! `[session] max_context` apply to repository `a` through `rules/a.toml` while repository `b` keeps the global value.

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod rules_limits_process {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::str::FromStr;
    use std::time::{Duration, Instant};

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::decide::ladder::Trouble;
    use agent_core::ids::{RunId, TaskId, TeamId};
    use agent_core::state::{
        Crew, Member, MergeMode, NewRun, Participant, RunEnd, State, TaskListText, Team, Timestamp,
    };
    use agent_core::status::TaskStatus;
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    const PATIENCE: Duration = Duration::from_secs(30);

    struct Daemon(Option<Child>);

    impl Daemon {
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

        fn stop(mut self) -> std::process::ExitStatus {
            let child = self.0.as_mut().expect("the daemon child");
            let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
            rustix::process::kill_process(pid, Signal::TERM).unwrap();
            let deadline = Instant::now() + PATIENCE;
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    self.0 = None;
                    return status;
                }
                assert!(Instant::now() < deadline, "the daemon did not end after SIGTERM");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let Some(child) = self.0.as_mut() else {
                return;
            };
            let _ignored_kill = child.kill();
            let _ignored_wait = child.wait();
        }
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    fn fake_claude() -> String {
        format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        )
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_daemon(root: &Path) -> Daemon {
        let child = Command::new(env!("CARGO_BIN_EXE_agent"))
            .arg("daemon")
            .arg("--prompts-dir")
            .arg(prompts())
            .env("AGENTS_HOME", root)
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon::new(child);
        let socket = root.join("agent.sock");
        eventually("the socket of the daemon", || socket.exists());
        daemon
    }

    fn config() -> String {
        format!(
            r#"
[agents.claude-1]
cli = "claude"

[plan]
bounces = 0

[tiers]
normal = ["claude-1"]

[binaries]
claude = "{}"
agentbus = "/usr/bin/true"

[sandbox]
mode = "off"

[verify]
sandbox = false

[repos.a]
base_branch = "main"
gate = ["true"]

[repos.b]
base_branch = "main"
gate = ["true"]

[limits]
runs_per_agent = 2

[disk]
low_free_gb = 0
min_free_gb = 0
"#,
            fake_claude()
        )
    }

    fn task_for(repo: &str) -> TaskId {
        match repo {
            "a" => "task-20261220-100000-aaaa".parse().unwrap(),
            _ => "task-20261220-100001-bbbb".parse().unwrap(),
        }
    }

    fn team_for(repo: &str) -> TeamId {
        match repo {
            "a" => "team-20261220-100000-aaaa".parse().unwrap(),
            _ => "team-20261220-100001-bbbb".parse().unwrap(),
        }
    }

    fn repo_name(repo: &str) -> RepoName {
        repo.parse().unwrap()
    }

    /// A solo team of `claude-1` in repository `repo`, with its task and worktree prepared for the fake CLI.
    fn solo_team(home: &Home, repo: &str, at: &str, status: TaskStatus) -> (Team, PathBuf) {
        let task = task_for(repo);
        let mut member = Member::new(task.clone(), Participant::Normal("claude-1".parse().unwrap()));
        if status == TaskStatus::Running {
            member.transition(TaskStatus::Running).unwrap();
        }
        let crew = Crew::solo(member).unwrap();
        let team = Team::new(
            team_for(repo),
            repo_name(repo),
            at.parse::<Timestamp>().unwrap(),
            MergeMode::Autopilot,
            TaskListText::new("Fix the typo.\n".to_owned()).unwrap(),
            crew,
        );
        let worktree = home.worktree_dir(&repo_name(repo), &task);
        crate::recorded_worktree::create(home, &worktree, "fixture\n");
        fs::write(worktree.join(".fake-scenario"), "done\n").unwrap();
        (team, worktree)
    }

    fn seed(home: &Home, state: &State) {
        fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
    }

    /// The value after `--max-turns` in the fake CLI arguments of `worktree`.
    fn max_turns_in(worktree: &Path) -> String {
        let text = fs::read_to_string(worktree.join(".fake-args")).unwrap();
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line == "--max-turns" {
                return lines.next().unwrap().to_owned();
            }
        }
        panic!("no --max-turns in {:?}", worktree.join(".fake-args"));
    }

    fn state_of(home: &Home) -> State {
        State::from_json(&fs::read_to_string(home.state_file()).unwrap()).unwrap()
    }

    fn renewals_reason(state: &State, repo: &str) -> Option<Trouble> {
        state
            .find_task(&task_for(repo))
            .unwrap()
            .member
            .renewals()
            .map(agent_core::state::Renewals::reason)
    }

    #[test]
    fn max_turns_comes_from_the_repository_rules() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        write(&home.config_file(), &config());
        write(&home.rules_dir().join("a.toml"), "[limits]\nmax_turns = 7\n");
        let (team_a, worktree_a) = solo_team(&home, "a", "2026-12-18T10:00:00Z", TaskStatus::Queued);
        let (team_b, worktree_b) = solo_team(&home, "b", "2026-12-18T10:00:00Z", TaskStatus::Queued);
        let mut state = State::new();
        state.insert_team(team_a).unwrap();
        state.insert_team(team_b).unwrap();
        seed(&home, &state);

        let daemon = start_daemon(home.root());
        eventually("both runs to record their arguments", || {
            worktree_a.join(".fake-args").exists() && worktree_b.join(".fake-args").exists()
        });
        let turns_a = max_turns_in(&worktree_a);
        let turns_b = max_turns_in(&worktree_b);
        assert!(daemon.stop().success());

        assert_eq!(turns_a, "7");
        assert_eq!(turns_b, "300");
    }

    #[test]
    fn restart_session_comes_from_the_repository_rules() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        write(&home.config_file(), &config());
        write(&home.rules_dir().join("a.toml"), "[restart]\nsession = \"same\"\n");
        let mut state = State::new();
        for repo in ["a", "b"] {
            let (mut team, _worktree) = solo_team(&home, repo, "2026-12-18T10:00:00Z", TaskStatus::Running);
            let round: agent_core::ids::RoundId = match repo {
                "a" => "round-20261220-100000-r111".parse().unwrap(),
                _ => "round-20261220-100001-r222".parse().unwrap(),
            };
            let task = task_for(repo);
            team.open_round(round.clone(), None, "2026-12-18T10:00:01Z".parse().unwrap())
                .unwrap();
            team.begin_run(
                &task,
                NewRun {
                    id: "run-20261220-100000-r111".parse().unwrap(),
                    at: "2026-12-18T10:00:02Z".parse().unwrap(),
                    session: Some("ses-1".parse().unwrap()),
                    rounds: vec![round],
                },
            )
            .unwrap();
            state.insert_team(team).unwrap();
        }
        seed(&home, &state);

        let daemon = start_daemon(home.root());
        eventually("both tasks to run their recovered run", || {
            let state = state_of(&home);
            ["a", "b"].iter().all(|repo| {
                state.find_task(&task_for(repo)).is_some_and(|found| {
                    found.member.runs().len() >= 2 && found.member.runs().last().is_some_and(|run| !run.is_running())
                })
            })
        });
        let state = state_of(&home);
        assert!(daemon.stop().success());

        assert_eq!(renewals_reason(&state, "a"), None);
        assert_eq!(renewals_reason(&state, "b"), Some(Trouble::DaemonDown));
    }

    #[test]
    fn session_max_context_comes_from_the_repository_rules() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        write(&home.config_file(), &config());
        write(&home.rules_dir().join("a.toml"), "[session]\nmax_context = 500\n");
        let mut state = State::new();
        for repo in ["a", "b"] {
            let (mut team, _worktree) = solo_team(&home, repo, "2026-12-18T10:00:00Z", TaskStatus::Running);
            let task = task_for(repo);
            let run: RunId = "run-20261220-100000-r111".parse().unwrap();
            {
                let mut member = team.find_mut(&task).unwrap().1;
                member
                    .begin_run(
                        run.clone(),
                        "2026-12-18T10:00:02Z".parse().unwrap(),
                        Some("ses-1".parse().unwrap()),
                    )
                    .unwrap();
                member
                    .end_run(
                        "2026-12-18T10:00:03Z".parse().unwrap(),
                        RunEnd::Reported {
                            outcome: agent_core::status::RunOutcome::Done,
                        },
                    )
                    .unwrap();
                member.transition(TaskStatus::Queued).unwrap();
            }
            let run_dir = home.run_dir(&task, &run);
            write(
                &run_dir.join("outcome.json"),
                r#"{"last_context":1000,"final_message":null}"#,
            );
            state.insert_team(team).unwrap();
        }
        seed(&home, &state);

        let daemon = start_daemon(home.root());
        eventually("both tasks to run their next run", || {
            let state = state_of(&home);
            ["a", "b"].iter().all(|repo| {
                state.find_task(&task_for(repo)).is_some_and(|found| {
                    found.member.runs().len() >= 2 && found.member.runs().last().is_some_and(|run| !run.is_running())
                })
            })
        });
        let state = state_of(&home);
        assert!(daemon.stop().success());

        assert_eq!(renewals_reason(&state, "a"), Some(Trouble::ContextBound));
        assert_eq!(renewals_reason(&state, "b"), None);
    }
}
