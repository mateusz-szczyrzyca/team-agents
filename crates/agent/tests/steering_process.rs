//! The `agent` binary as processes, the way a person steers it: a task that asks and is answered with `agent answer
//! --file`, and a running task that is paused, unpaused and stopped with `agent pause`, `unpause` and `stop`.

#[cfg(test)]
#[path = "support/daemon_output.rs"]
mod daemon_output;

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod steering_process {
    use crate::daemon_output::{self, DaemonOutputFiles};
    use std::num::NonZeroU32;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::time::{Duration, Instant};

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    /// A child process that is killed and waited for when the guard is dropped, so that a test that panics before it
    /// stops the process leaves none behind. Dereferences to the [`Child`].
    struct Reaped(Option<Child>);

    impl Reaped {
        /// Guards `child`.
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

        /// Gives the child back, for a call that consumes it, and disarms the guard.
        fn into_child(mut self) -> Child {
            self.0.take().expect("the child is there until it is taken")
        }
    }

    impl std::ops::Deref for Reaped {
        type Target = Child;

        fn deref(&self) -> &Child {
            self.0.as_ref().expect("the child is there until it is taken")
        }
    }

    impl std::ops::DerefMut for Reaped {
        fn deref_mut(&mut self) -> &mut Child {
            self.0.as_mut().expect("the child is there until it is taken")
        }
    }

    impl Drop for Reaped {
        fn drop(&mut self) {
            // A guard whose child was taken has nothing to stop.
            let Some(child) = self.0.as_mut() else {
                return;
            };
            // `kill` refuses a child that is already gone (waited for by the test): the process is gone, which is what
            // the guard is for. Any other failure is said on stderr, as a drop cannot return it.
            if let Err(error) = child.kill()
                && error.kind() != std::io::ErrorKind::InvalidInput
            {
                eprintln!("the process of a test was not killed: {error}");
            }
            if let Err(error) = child.wait() {
                eprintln!("the process of a test was not waited for: {error}");
            }
        }
    }

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(30);

    const TASK: &str = "task-20261111-153001-k3x9";

    const LIST: &str = "Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n";

    fn agent() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn task() -> TaskId {
        TaskId::from_str(TASK).unwrap()
    }

    fn repo() -> RepoName {
        RepoName::from_str("team-agents").unwrap()
    }

    /// A home whose `claude` is the stand-in, with a queued solo task whose worktree runs `scenario`.
    fn seeded(scenario: &str) -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{fake}\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n"
            ),
        )
        .unwrap();
        let member = Member::new(task(), Participant::Normal("claude-1".parse().unwrap()));
        let team = Team::new(
            TeamId::from_str("team-20261111-153000-t5m8").unwrap(),
            repo(),
            Timestamp::from_str("2026-11-11T19:15:00Z").unwrap(),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            Crew::solo(member).unwrap(),
        );
        let mut state = State::new();
        state.insert_team(team).unwrap();
        std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
        let worktree = home.worktree_dir(&repo(), &task());
        crate::recorded_worktree::create_on_branch(
            &home,
            &worktree,
            crate::recorded_worktree::FIXTURE_WORK_BRANCH,
            None,
            "fixture\n",
        );
        std::fs::write(worktree.join(".fake-scenario"), scenario).unwrap();
        (dir, home)
    }

    fn scenario(home: &Home, text: &str) {
        std::fs::write(home.worktree_dir(&repo(), &task()).join(".fake-scenario"), text).unwrap();
    }

    fn start_daemon(home: &Home) -> Reaped {
        let child = Reaped::new(
            agent()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"))
                .env("AGENTS_HOME", home.root())
                .stdin(Stdio::null())
                .daemon_output_in(home.root())
                .spawn()
                .unwrap(),
        );
        eventually("the socket", || home.socket_file().exists());
        child
    }

    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Runs `agent` with `args` against `home`.
    fn run(home: &Home, args: &[&str]) -> Output {
        agent().args(args).env("AGENTS_HOME", home.root()).output().unwrap()
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    /// What `agent status` says of the task.
    fn status(home: &Home) -> String {
        text(run(home, &["status", TASK]).stdout)
    }

    fn task_status_line(home: &Home, task: &str) -> String {
        text(run(home, &["status", task]).stdout)
            .lines()
            .find(|line| line.contains(task))
            .unwrap_or_default()
            .to_owned()
    }

    /// The status of the task, as the line of `agent status` that names it ends with it, and what follows it.
    fn task_line(home: &Home) -> String {
        status(home)
            .lines()
            .find(|line| line.trim_start().starts_with(TASK))
            .unwrap_or_default()
            .to_owned()
    }

    fn stop_daemon(home: &Home, daemon: Reaped) {
        let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        let output = daemon_output::wait(daemon.into_child(), home.root());
        assert!(output.status.success(), "{output:?}");
    }

    fn questions_file(home: &Home) -> PathBuf {
        home.questions_file(&task(), NonZeroU32::new(1).unwrap())
    }

    #[test]
    fn a_task_that_asks_leaves_its_file_and_a_notification_and_goes_on_with_the_answers_of_agent_answer_file() {
        let (_dir, home) = seeded("busy");
        scenario(
            &home,
            &format!(
                "questions {}",
                home.run_questions_file(&task(), NonZeroU32::new(1).unwrap()).display()
            ),
        );
        let daemon = start_daemon(&home);

        eventually("the questions to be asked", || {
            status(&home).contains("questions number 1 wait for answers")
        });

        let file = std::fs::read_to_string(questions_file(&home)).unwrap();
        assert!(
            file.contains(&format!("agent answer {TASK}")),
            "the instructions: {file}"
        );
        let notes: Vec<String> = std::fs::read_dir(home.notifications_dir())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains(TASK) && notes[0].contains("questions-1.md"),
            "{notes:?}"
        );

        let answers = home.root().join("answers.md");
        std::fs::write(&answers, file.replace("**Verdict:**\n", "**Verdict:** ok\n")).unwrap();
        scenario(&home, "done");
        let answered = run(&home, &["answer", TASK, "--file", answers.to_str().unwrap()]);
        assert!(answered.status.success(), "{answered:?}");
        assert!(text(answered.stdout).contains("Answered questions number 1"));
        eventually("the task to be done", || task_line(&home).ends_with("  done"));

        let args = std::fs::read_to_string(home.worktree_dir(&repo(), &task()).join(".fake-args")).unwrap();
        assert!(
            args.contains("the human accepts the recommendation: a) — simpler (fake)"),
            "{args}"
        );
        stop_daemon(&home, daemon);
    }

    #[test]
    fn pause_unpause_and_stop_change_the_status_and_the_activity_names_the_client() {
        let (_dir, home) = seeded("busy");
        let daemon = start_daemon(&home);
        eventually("the task to run", || task_line(&home).contains("  running"));

        let paused = run(&home, &["pause", TASK]);
        assert!(paused.status.success(), "{paused:?}");
        assert_eq!(text(paused.stdout), format!("Paused {TASK}\n"));
        assert!(task_line(&home).ends_with("  paused"), "{}", status(&home));

        let unpaused = run(&home, &["unpause", TASK]);
        assert!(unpaused.status.success(), "{unpaused:?}");
        eventually("the task to run again", || task_line(&home).contains("  running"));

        let stopped = run(&home, &["stop", TASK]);
        assert!(stopped.status.success(), "{stopped:?}");
        assert!(
            task_line(&home).ends_with("  stopped (by the human)"),
            "{}",
            status(&home)
        );

        let again = run(&home, &["stop", TASK]);
        assert_eq!(again.status.code(), Some(1));
        assert!(text(again.stderr).contains("already stopped"));
        stop_daemon(&home, daemon);
        let state = agent_core::state::State::from_json(&std::fs::read_to_string(home.state_file()).unwrap()).unwrap();
        let found = state.find_task(&task()).unwrap();
        let controls: Vec<serde_json::Value> = agent_runtime::history::Reader::open(&home.history_file())
            .unwrap()
            .team_records(found.team.id())
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.record {
                agent_core::history::Record::Event(event) => match event.event {
                    agent_core::history::HistoryEvent::Controlled { action, by, tasks, .. }
                        if tasks.contains(&task()) =>
                    {
                        Some(serde_json::json!({"kind":"control", "action":action,"by":by}))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        let actions: Vec<&str> = controls.iter().map(|line| line["action"].as_str().unwrap()).collect();
        assert_eq!(actions, ["pause", "unpause", "stop"]);
        assert!(
            controls
                .iter()
                .all(|line| line["by"] == serde_json::json!({"kind": "cli"})),
            "{controls:?}"
        );
    }

    fn build_swap_bus(home: &Home) -> std::path::PathBuf {
        let bus_binary = home.root().join("agentbus-under-test");
        let built = Command::new("go")
            .args(["build", "-o"])
            .arg(&bus_binary)
            .arg(".")
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus"))
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", text(built.stderr));
        let config = std::fs::read_to_string(home.config_file()).unwrap();
        std::fs::write(
            home.config_file(),
            config.replace(
                "[binaries]",
                &format!("[binaries]\nagentbus = \"{}\"", bus_binary.display()),
            ),
        )
        .unwrap();

        bus_binary
    }

    fn create_swap_bus_team(home: &Home, bus_binary: &Path, team_id: &str, coord_id: &TaskId, member_id: &TaskId) {
        let bus_team = serde_json::json!({
            "id": team_id,
            "repo": "team-agents",
            "lead": "claude-1",
            "members": {
                "claude-1": {"agent": "claude-1", "task": coord_id.as_str(),
                    "branch": "agents/claude-1", "worktree": home.worktree_dir(&repo(), coord_id),
                    "state": "active", "tier": "normal"},
                "claude-2": {"agent": "claude-2", "task": member_id.as_str(),
                    "branch": "agents/claude-2", "worktree": home.worktree_dir(&repo(), member_id),
                    "state": "active", "tier": "normal"}
            }
        });
        let mut create = Command::new(bus_binary)
            .arg("team-create")
            .arg("--dir")
            .arg(home.root().join("bus"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            create
                .stdin
                .take()
                .unwrap()
                .write_all(bus_team.to_string().as_bytes())
                .unwrap();
        }
        let created = create.wait_with_output().unwrap();
        assert!(created.status.success(), "{}", text(created.stderr));
    }

    #[test]
    fn a_daemon_dropped_without_a_stop_leaves_no_process() {
        let (_dir, home) = seeded("busy");
        let daemon = start_daemon(&home);
        let proc_entry = Path::new("/proc").join(daemon.id().to_string());
        assert!(proc_entry.exists(), "the daemon runs before it is dropped");

        drop(daemon);

        eventually("the daemon process to be gone", || !proc_entry.exists());
    }

    #[test]
    fn team_coordinator_swapped_to_opencode_agent_runs_opencode_in_the_same_worktree() {
        use agent_core::state::TeamMembers;
        const COORD_TASK: &str = "task-20261111-153001-c001";
        const MEMBER_TASK: &str = "task-20261111-153001-m001";
        const TEAM_ID: &str = "team-20261111-153000-t001";

        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        let fake_claude = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let fake_opencode = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-opencode.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n\
                 [agents.claude-2]\ncli = \"claude\"\n\
                 [agents.opencode-1]\ncli = \"opencode\"\n\
                 [plan]\nbounces = 0\n\
                 [tiers]\nnormal = [\"claude-1\", \"claude-2\", \"opencode-1\"]\n\
                 [binaries]\nclaude = \"{fake_claude}\"\nopencode = \"{fake_opencode}\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n"
            ),
        )
        .unwrap();

        let bus_binary = build_swap_bus(&home);

        let coord_id = TaskId::from_str(COORD_TASK).unwrap();
        let member_id = TaskId::from_str(MEMBER_TASK).unwrap();
        let coord_member = Member::new(coord_id.clone(), Participant::Normal("claude-1".parse().unwrap()));
        let team_member = Member::new(member_id.clone(), Participant::Normal("claude-2".parse().unwrap()));
        let crew = Crew::team(TeamMembers {
            coordinator: coord_member,
            members: vec![team_member],
            workers: vec![],
        })
        .unwrap();
        let team = Team::new(
            TeamId::from_str(TEAM_ID).unwrap(),
            repo(),
            Timestamp::from_str("2026-11-11T19:15:00Z").unwrap(),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        );
        let mut state = State::new();
        state.insert_team(team).unwrap();
        std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();

        let coord_worktree = home.worktree_dir(&repo(), &coord_id);
        crate::recorded_worktree::create(&home, &coord_worktree, "fixture\n");
        std::fs::write(coord_worktree.join(".fake-scenario"), "busy").unwrap();

        let member_worktree = home.worktree_dir(&repo(), &member_id);
        crate::recorded_worktree::create(&home, &member_worktree, "fixture\n");
        std::fs::write(member_worktree.join(".fake-scenario"), "busy").unwrap();

        create_swap_bus_team(&home, &bus_binary, TEAM_ID, &coord_id, &member_id);

        let daemon = start_daemon(&home);
        eventually("coordinator task to run", || {
            task_status_line(&home, COORD_TASK).contains("  running")
        });

        // Set scenario to serena-reads for opencode's run in the same worktree.
        std::fs::write(coord_worktree.join(".fake-scenario"), "serena-reads").unwrap();

        let swapped = run(&home, &["swap", COORD_TASK, "opencode-1"]);
        assert!(swapped.status.success(), "{}", text(swapped.stderr));
        let stdout = text(swapped.stdout);
        assert!(
            stdout.contains(&format!("{COORD_TASK}: claude-1 → opencode-1 (run stopped)")),
            "{stdout}"
        );

        let deadline = Instant::now() + PATIENCE;
        let opencode_started = loop {
            if std::fs::read_to_string(coord_worktree.join(".fake-args"))
                .is_ok_and(|args| args.contains("--format\njson"))
            {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let last_status = text(run(&home, &["status"]).stdout);
        let activity = std::fs::read_to_string(home.activity_log(&coord_id));
        stop_daemon(&home, daemon);
        assert!(opencode_started, "OpenCode did not start: {last_status}\n{activity:?}");

        let final_state = State::from_json(&std::fs::read_to_string(home.state_file()).unwrap()).unwrap();
        let found = final_state.find_task(&coord_id).unwrap();
        assert_eq!(found.member.agent().name(), "opencode-1");
        assert_eq!(found.member.past_holders().len(), 1);
        assert_eq!(found.member.past_holders()[0].agent.name(), "claude-1");
    }
}
