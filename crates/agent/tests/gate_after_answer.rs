//! The `agent` binary as processes: a gate that failed twice on a commit is answered without running, and it runs again
//! once the human answered the questions of the task, because the answer may have fixed what the gate reported.

#[cfg(test)]
#[path = "support/daemon_output.rs"]
mod daemon_output;

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod gate_after_answer {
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
    const PATIENCE: Duration = Duration::from_secs(60);

    const TASK: &str = "task-20261111-153001-k3x9";

    const LIST: &str = "Build it.\n";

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

    /// Runs git for the setup of a test and returns its output.
    fn git(dir: &Path, args: &[&str]) -> String {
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
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A home whose `claude` is the stand-in, with a solo task whose worktree is a git repository with one commit. The
    /// gate command appends one line to `runs` each time it runs, and fails.
    fn seeded(scenario: &str, runs: &Path) -> (tempfile::TempDir, Home, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(&dir.path().canonicalize().unwrap()));
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        // The gate records its runs in a file outside its checkout, which the sandbox refuses.
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{fake}\"\n\
                 [verify]\nsandbox = false\n[repos.team-agents]\nbase_branch = \"main\"\ngate = [\"/bin/sh\", \"-c\", 'printf \"x\\n\" >> \"$0\"; exit 1', \"{}\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                runs.display()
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
        crate::recorded_worktree::create(&home, &worktree, "Hello\n");
        let common = PathBuf::from(git(
            &worktree,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ));
        // The stand-in's own files stay out of the tree, which must be clean for the gate to be recorded as clean.
        std::fs::write(common.join("info/exclude"), ".fake-*\n").unwrap();
        std::fs::write(worktree.join(".fake-scenario"), scenario).unwrap();
        (dir, home, worktree)
    }

    fn scenario(worktree: &Path, text: &str) {
        std::fs::write(worktree.join(".fake-scenario"), text).unwrap();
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

    /// Runs `agent gate` in the worktree of the task, as an agent does.
    fn gate(home: &Home, worktree: &Path) -> Output {
        agent()
            .arg("gate")
            .current_dir(worktree)
            .env("AGENTS_HOME", home.root())
            .output()
            .unwrap()
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    /// The status line of the task in `agent status`.
    fn task_line(home: &Home) -> String {
        text(run(home, &["status", TASK]).stdout)
            .lines()
            .find(|line| line.contains(TASK))
            .unwrap_or_default()
            .to_owned()
    }

    /// How many times the gate command ran: one line each.
    fn runs(path: &Path) -> usize {
        std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
    }

    /// The last gate record of the task.
    fn record(home: &Home) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(home.root().join("records").join(TASK).join("gate.json")).unwrap())
            .unwrap()
    }

    /// The log of the last gate of the task, as the record names it.
    fn last_log(home: &Home) -> String {
        let log = record(home)["result"]["log"].as_str().unwrap().to_owned();
        std::fs::read_to_string(log).unwrap()
    }

    fn stop_daemon(home: &Home, daemon: Reaped) {
        let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        let output = daemon_output::wait(daemon.into_child(), home.root());
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn agent_gate_runs_again_on_the_same_commit_after_the_human_answers() {
        let runs_file_dir = tempfile::tempdir().unwrap();
        let runs_file = runs_file_dir.path().join("gate-runs");
        let (_dir, home, worktree) = seeded("", &runs_file);
        let questions = home.questions_file(&task(), NonZeroU32::new(1).unwrap());
        scenario(
            &worktree,
            &format!(
                "questions {}",
                home.run_questions_file(&task(), NonZeroU32::new(1).unwrap()).display()
            ),
        );
        let daemon = start_daemon(&home);
        eventually("the questions to be asked", || {
            task_line(&home).contains("questions number 1 wait for answers")
        });

        // Two failures of the gate on the commit: the third `agent gate` is answered without running.
        let first = gate(&home, &worktree);
        assert!(!first.status.success(), "{first:?}");
        assert_eq!(runs(&runs_file), 1);
        gate(&home, &worktree);
        assert_eq!(runs(&runs_file), 2);
        gate(&home, &worktree);
        assert_eq!(runs(&runs_file), 2, "the failure is reused before the answer");
        assert!(last_log(&home).contains("gate: not run again"), "{}", last_log(&home));

        // The human answers; the answer comes after the failures.
        let file = std::fs::read_to_string(&questions).unwrap();
        let answers = home.root().join("answers.md");
        std::fs::write(&answers, file.replace("**Verdict:**\n", "**Verdict:** ok\n")).unwrap();
        scenario(&worktree, "done");
        let answered = run(&home, &["answer", TASK, "--file", answers.to_str().unwrap()]);
        assert!(answered.status.success(), "{answered:?}");
        eventually("the task to be done", || task_line(&home).ends_with("  done"));

        // The fourth gate runs on the same commit and is recorded with it.
        let fourth = gate(&home, &worktree);
        assert!(!fourth.status.success(), "{fourth:?}");
        assert_eq!(runs(&runs_file), 3, "the gate runs again after the answer");
        let head = git(&worktree, &["rev-parse", "HEAD"]);
        assert_eq!(record(&home)["result"]["head"], serde_json::json!(head));
        assert_eq!(record(&home)["result"]["outcome"]["kind"], serde_json::json!("failed"));
        stop_daemon(&home, daemon);
    }
}
