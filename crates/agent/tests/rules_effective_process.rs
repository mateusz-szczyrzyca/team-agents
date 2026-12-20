//! The effective rules of a repository, end to end: a daemon with two repositories `a` and `b`, rules only for `a`, and
//! the project sections `[review]`, `[merge]`, `[publish]`, `[findings]` and `[security]` read from the rules of the
//! repository whose team works; `b` and an installation without `rules/` keep the defaults.

/// A fake GitHub that serves more than one repository, keyed by the slug of its remote.
#[cfg(test)]
#[path = "support/fake_github_slug.rs"]
mod fake_github_slug;

#[cfg(test)]
mod rules_effective_process {
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use agent_core::history::{HistoryEvent, Record};
    use agent_core::kinds::Role;
    use agent_core::log::LogEvent;
    use agent_core::state::{ItemPhase, MergeConflict, State};
    use agent_runtime::history::Reader;
    use rustix::process::{Pid, Signal};
    use serde_json::json;

    use super::fake_github_slug::{ACCOUNT, FakeGitHub, MergeAnswer};

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(90);

    /// The task list of every team: one item for the member, naming the file the finding of the test matches.
    const LIST: &str = "Write the guide.\n\n1. Guide\n[ ] 1.1 The walkthrough\n    Write `src/lib.rs`.\n";

    /// The plan of the member: its one step is done, and the step names the requirement of the item.
    const MEMBER_PLAN: &str = "\
Write the walkthrough of the guide.

1. Draft
[x] 1.1 Write the walkthrough
    Files: README.md
    For: R1
    Check: exists README.md
";

    /// The plan of the lead: its one step is done once the member's item is integrated.
    const LEAD_PLAN: &str = "\
Integrate the work of the item.

1. Integration
[x] 1.1 Integrate the member's branch
    Files: README.md
    For: R1
    Check: exists README.md
";

    /// The threat document the security checker reads.
    const THREATS: &str = "# Threats\n\nA change that widens what an agent can do needs a full read.\n";

    /// Investigators that approve every review they are asked, and pass every security check.
    const APPROVING: &str = "security-verdict:PASS";

    /// Investigators of whom the first to review requests changes and every later one approves.
    const REQUEST_THEN_APPROVE: &str = "structured-commit-once";

    /// A lead that plans, integrates the member's branch and then does nothing.
    const LEAD_PLAIN: &str = "plan-sleep:lead,integrate-step:1.1";

    /// A member that does its work and finishes its plan.
    const MEMBER_PLAIN: &str = "work,plan-done:walk";

    /// The `agentbus` built from `agentbus/`, once for this file.
    fn agentbus_binary() -> &'static Path {
        static BINARY: OnceLock<PathBuf> = OnceLock::new();
        BINARY.get_or_init(|| {
            if let Some(prebuilt) = std::env::var_os("AGENTBUS_UNDER_TEST") {
                let binary = PathBuf::from(prebuilt);
                assert!(
                    binary.exists(),
                    "AGENTBUS_UNDER_TEST names {binary:?}, which does not exist"
                );
                return binary;
            }
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus");
            let binary = Path::new(env!("CARGO_TARGET_TMPDIR")).join("agentbus-under-test-of-rules-effective");
            let built = Command::new("go")
                .arg("build")
                .arg("-o")
                .arg(&binary)
                .arg(".")
                .current_dir(&source)
                .output()
                .unwrap();
            assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
            binary
        })
    }

    /// Runs git for the setup of a test and asserts that it succeeded.
    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// The text of a command's stdout.
    fn stdout(output: &Output) -> String {
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Calls `check` until it returns true, for at most [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The fake GitHub, served by the runtime of a thread of its own; its controls stay on the test thread.
    struct Github {
        fake: Option<FakeGitHub>,
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Github {
        /// Starts the fake for the bare repositories `origins`; its base URL is the second value.
        fn start(origins: &[&Path]) -> (Self, String) {
            let origins: Vec<PathBuf> = origins.iter().map(|origin| (*origin).to_path_buf()).collect();
            let (found, wait) = std::sync::mpsc::channel();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let thread = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let refs: Vec<&Path> = origins.iter().map(PathBuf::as_path).collect();
                    let fake = FakeGitHub::start(&refs).await.unwrap();
                    found.send((fake.url(), fake)).unwrap();
                    stopped.await.unwrap();
                });
            });
            let (url, fake) = wait.recv().unwrap();
            (
                Self {
                    fake: Some(fake),
                    stop: Some(stop),
                    thread: Some(thread),
                },
                url,
            )
        }

        /// The controls of the fake.
        fn fake(&self) -> &FakeGitHub {
            self.fake.as_ref().expect("the fake GitHub")
        }
    }

    impl Drop for Github {
        fn drop(&mut self) {
            self.fake.take();
            if let (Some(stop), Some(thread)) = (self.stop.take(), self.thread.take()) {
                stop.send(()).unwrap();
                thread.join().unwrap();
            }
        }
    }

    /// A home with the scratch repositories `a` and `b` whose remotes the fake GitHub serves, a lead, a member, three
    /// investigators and an optional `rules/a.toml`; the daemon is started by [`World::start`].
    struct World {
        _dir: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        daemon: Option<Child>,
        github: Github,
    }

    impl World {
        /// A world whose investigators, lead and member run `investigators`, `lead` and `member` scenarios, with `rules_a`
        /// as `rules/a.toml` unless it is `None`, and `extra` appended to `agents.toml`.
        fn new(investigators: &str, lead: &str, member: &str, rules_a: Option<&str>, extra: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            std::fs::create_dir(&home).unwrap();
            let mut origins = Vec::new();
            for name in ["a", "b"] {
                let origin = root.join("octo").join(format!("{name}.git"));
                std::fs::create_dir_all(&origin).unwrap();
                git(&origin, &["init", "-q", "--bare", "-b", "main"]);
                origins.push(origin);
                let repo = root.join(name);
                std::fs::create_dir(&repo).unwrap();
                git(&repo, &["init", "-q", "-b", "main"]);
                git(
                    &repo,
                    &["remote", "add", "origin", origins.last().unwrap().to_str().unwrap()],
                );
                std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
                std::fs::create_dir(repo.join("src")).unwrap();
                std::fs::write(repo.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
                std::fs::write(repo.join("list.md"), LIST).unwrap();
                git(&repo, &["add", "README.md", "src/lib.rs"]);
                git(&repo, &["commit", "-q", "-m", "First"]);
                git(&repo, &["push", "-q", "origin", "main"]);
            }
            let origin_refs: Vec<&Path> = origins.iter().map(PathBuf::as_path).collect();
            let (github, url) = Github::start(&origin_refs);
            let mut config = String::new();
            for (name, kind, scenario) in [
                ("inv-1", "investigators", investigators),
                ("inv-2", "investigators", investigators),
                ("inv-3", "investigators", investigators),
                ("claude-lead", "agents", lead),
                ("claude-1", "agents", member),
            ] {
                write!(
                    config,
                    "[{kind}.{name}]\ncli = \"claude\"\nargs = [\"--scenario\", \"{scenario}\", \"--as\", \"{name}\", \
                     \"--bus-bin\", \"{bus}\", \"--bus-dir\", \"{home}/bus\", \"--home\", \"{home}\"]\n",
                    bus = agentbus_binary().display(),
                    home = home.display(),
                )
                .unwrap();
            }
            write!(
                config,
                "[tiers]\nnormal = [\"claude-lead\", \"claude-1\"]\n[binaries]\nclaude = \"{}\"\n\
                 agentbus = \"{}\"\n[github]\napi_base = \"{url}\"\ntrusted_accounts = [\"{ACCOUNT}\"]\n\
                 [repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [repos.b]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/team-cli.sh")
                    .display(),
                agentbus_binary().display(),
            )
            .unwrap();
            config.push_str(extra);
            std::fs::write(home.join("agents.toml"), config).unwrap();
            if let Some(rules) = rules_a {
                std::fs::create_dir_all(home.join("rules")).unwrap();
                std::fs::write(home.join("rules/a.toml"), rules).unwrap();
            }
            let secrets = home.join("secrets.toml");
            std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
            std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
            std::fs::create_dir_all(home.join("fake-plans")).unwrap();
            std::fs::write(home.join("fake-plans/walk.md"), format!("{MEMBER_PLAN}\n")).unwrap();
            std::fs::write(home.join("fake-plans/lead.md"), format!("{LEAD_PLAN}\n")).unwrap();
            std::fs::create_dir_all(home.join("fake-scripts")).unwrap();
            let fix_script = home.join("fake-scripts/review-fix.sh");
            std::fs::write(
                &fix_script,
                "#!/usr/bin/env bash\nset -eu\necho \"reviewed\" > review-fix.txt\ngit add review-fix.txt\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m \"Fix the findings\" -m \"Step: 1.1\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&fix_script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            let merge_script = home.join("fake-scripts/merge-base-step.sh");
            std::fs::write(
                &merge_script,
                "#!/usr/bin/env bash\nset -eu\nwhile [ ! -e .fake-base-ready ]; do sleep 0.05; done\nrm -f .fake-base-ready\n\
                 exclude=$(git rev-parse --git-path info/exclude)\n\
                 grep -qxF '.fake-*' \"$exclude\" 2>/dev/null || printf '%s\\n' '.fake-*' >> \"$exclude\"\n\
                 git fetch -q origin main\n\
                 git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge -q --no-ff --no-edit \\\n\
                 -m \"Merge the base\" -m \"Step: 1.1\" origin/main\n",
            )
            .unwrap();
            std::fs::set_permissions(&merge_script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            std::fs::create_dir_all(home.join("security")).unwrap();
            std::fs::write(home.join("security/security-threats.md"), THREATS).unwrap();
            Self {
                _dir: dir,
                root,
                home,
                daemon: None,
                github,
            }
        }

        /// Starts the daemon and waits until its socket exists.
        fn start(&mut self) {
            let socket = self.home.join("agent.sock");
            let daemon = Command::new(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"))
                .env("AGENTS_HOME", &self.home)
                .current_dir(self.root.join("a"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            self.daemon = Some(daemon);
            eventually("the socket of the daemon", || socket.exists());
        }

        /// Ends the daemon with SIGTERM and waits for it to end.
        fn stop(&mut self) {
            if let Some(mut daemon) = self.daemon.take() {
                let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, Signal::TERM).unwrap();
                daemon.wait().unwrap();
            }
        }

        /// The `agent` binary in the scratch repository `repo` of this home.
        fn command(&self, repo: &str) -> Command {
            let mut agent = Command::new(env!("CARGO_BIN_EXE_agent"));
            agent.current_dir(self.root.join(repo)).env("AGENTS_HOME", &self.home);
            agent
        }

        /// Starts the team of the scratch repository `repo`.
        fn run(&self, repo: &str) {
            let output = self
                .command(repo)
                .args([
                    "run",
                    "claude-lead",
                    "claude-1",
                    "--coordinator",
                    "claude-lead",
                    "-f",
                    "list.md",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }

        /// The commit the branch `main` of the bare remote of `repo` points at.
        fn origin_main(&self, repo: &str) -> String {
            let output = Command::new("git")
                .arg("--git-dir")
                .arg(self.root.join("octo").join(format!("{repo}.git")))
                .args(["rev-parse", "main"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            stdout(&output).trim().to_owned()
        }

        /// Moves `main` of the remote of `repo` on by one commit of a file no task touches.
        fn move_base(&self, repo: &str) {
            let checkout = self.root.join(repo);
            std::fs::write(checkout.join("base-file.txt"), "moved\n").unwrap();
            git(&checkout, &["add", "base-file.txt"]);
            git(&checkout, &["commit", "-q", "-m", "Move the base"]);
            let origin = self.root.join("octo").join(format!("{repo}.git"));
            git(
                &checkout,
                &["push", "-q", origin.to_str().unwrap(), "HEAD:refs/heads/main"],
            );
        }

        /// The worktree of `task` in `repo`.
        fn worktree(&self, repo: &str, task: &agent_core::ids::TaskId) -> PathBuf {
            self.home.join("worktrees").join(repo).join(task.as_str())
        }

        /// The prompt of the `run`-th run of `task` in `repo`, as the stand-in CLI kept it in the repository's records.
        fn recorded_prompt(&self, repo: &str, task: &agent_core::ids::TaskId, run: u32) -> PathBuf {
            self.root
                .join(repo)
                .join(".git/fake-records")
                .join(task.as_str())
                .join(format!(".fake-prompt-{run}"))
        }

        /// The notifications written so far.
        fn notifications(&self) -> Vec<String> {
            let Ok(entries) = std::fs::read_dir(self.home.join("notifications")) else {
                return Vec::new();
            };
            let mut texts: Vec<String> = entries
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_none_or(|extension| extension != "tmp"))
                .filter_map(|path| std::fs::read_to_string(path).ok())
                .collect();
            texts.sort();
            texts
        }

        /// The daemon state, or `None` when it has not been saved yet.
        fn state(&self) -> Option<State> {
            let text = std::fs::read_to_string(self.home.join("state.json")).ok()?;
            State::from_json(&text).ok()
        }

        /// The item `1.1` of the only team, through `read`.
        fn with_item<R>(&self, read: impl FnOnce(&agent_core::state::ItemProgress) -> R) -> Option<R> {
            let state = self.state()?;
            let team = state.teams().first()?;
            let item = team.item("1.1".parse().ok()?)?;
            Some(read(item))
        }

        /// How many runs of the security checker the stand-in CLI has made.
        fn checker_runs(&self) -> usize {
            match std::fs::read_to_string(self.home.join("security-runs.txt")) {
                Ok(text) => text.lines().count(),
                Err(_) => 0,
            }
        }

        /// The records of the only team in the history, or an empty list when no history exists yet.
        fn records(&self, team: &agent_core::ids::TeamId) -> Vec<agent_core::history::SequencedRecord> {
            Reader::open(&self.home.join("history.db"))
                .ok()
                .and_then(|reader| reader.team_records(team).ok())
                .unwrap_or_default()
        }

        /// The daemon log rows of the history, or an empty list when no history exists yet.
        fn daemon_logs(&self) -> Vec<agent_core::log::LogEntry> {
            Reader::open(&self.home.join("history.db"))
                .ok()
                .and_then(|reader| reader.daemon_logs().ok())
                .unwrap_or_default()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// The IDs of the team, its lead and its member, once the daemon has saved them.
    #[derive(Clone)]
    struct TeamInfo {
        /// The team.
        team: agent_core::ids::TeamId,
        /// The lead task.
        lead: agent_core::ids::TaskId,
        /// The member task.
        member: agent_core::ids::TaskId,
    }

    /// The IDs of the only team of `world`, or `None` before the daemon saved it.
    fn team_info(world: &World) -> Option<TeamInfo> {
        let state = world.state()?;
        let team = state.teams().first()?;
        let roster = team.crew().roster();
        let lead = roster
            .iter()
            .find(|(role, _)| *role == Role::Coordinator)?
            .1
            .task()
            .clone();
        let member = roster.iter().find(|(role, _)| *role == Role::Member)?.1.task().clone();
        Some(TeamInfo {
            team: team.id().clone(),
            lead,
            member,
        })
    }

    /// Waits for the daemon to save the team and returns its IDs.
    fn wait_team(world: &World) -> TeamInfo {
        eventually("the team to be saved", || team_info(world).is_some());
        team_info(world).unwrap()
    }

    /// Waits until item `1.1` of the only team is done.
    fn wait_item_done(world: &World, what: &str) {
        let deadline = Instant::now() + PATIENCE;
        while !world
            .with_item(|item| matches!(item.phase(), ItemPhase::Done { .. }))
            .unwrap_or(false)
        {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Counts the events of `team` in the history that `matches` accepts.
    fn event_count(world: &World, team: &agent_core::ids::TeamId, matches: impl Fn(&HistoryEvent) -> bool) -> usize {
        world
            .records(team)
            .iter()
            .filter_map(|stored| match &stored.record {
                Record::Event(event) => Some(&event.event),
                _ => None,
            })
            .filter(|event| matches(event))
            .count()
    }

    /// Whether the lead of `info` in `world` has an open question in the saved state.
    fn lead_has_open_question(world: &World, info: &TeamInfo) -> bool {
        world
            .state()
            .and_then(|state| {
                state
                    .find_task(&info.lead)
                    .map(|found| found.member.open_question().is_some())
            })
            .unwrap_or(false)
    }

    /// Seeds an open finding `F-1` on `src/lib.rs` in the notebook of `repo`.
    fn write_finding(world: &World, repo: &str) {
        let directory = world.home.join("bus/notebooks").join(repo);
        std::fs::create_dir_all(&directory).unwrap();
        let record = json!({
            "op": "add",
            "id": "F-1",
            "ts": "2099-01-01T00:00:00Z",
            "author": "claude-1",
            "task": "task-20261120-000000-aaaa",
            "kind": "trap",
            "paths": ["src/lib.rs"],
            "text": "Use the checked helper"
        });
        std::fs::write(directory.join("findings.jsonl"), format!("{record}\n")).unwrap();
    }

    #[test]
    fn review_rules_of_a_limit_fix_passes_and_ask_the_human() {
        let mut world = World::new(
            REQUEST_THEN_APPROVE,
            "plan-sleep:lead,integrate-step:1.1,ask-here",
            MEMBER_PLAIN,
            Some("[review]\nfix_passes = 0\n"),
            "",
        );
        world.start();
        world.run("a");
        let info = wait_team(&world);
        eventually("the lead to ask the human after both reviewers request changes", || {
            lead_has_open_question(&world, &info)
                && world
                    .with_item(|item| matches!(item.phase(), ItemPhase::InReview { .. }))
                    .unwrap_or(false)
        });
        world.stop();

        let state = world.state().unwrap();
        let team = state.team(&info.team).unwrap();
        let item = team.item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::InReview { .. }), "{:?}", item.phase());
        assert!(
            item.fix_passes().is_empty(),
            "no fix pass started: {}",
            item.fix_passes().len()
        );
        assert!(state.find_task(&info.lead).unwrap().member.open_question().is_some());
        let question = world
            .home
            .join("records")
            .join(info.lead.as_str())
            .join("questions-1.md");
        assert!(question.is_file(), "the lead's question file {question:?} exists");
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::ReviewSubmitted { .. }
            )) >= 2
        );
        assert_eq!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::FixPassStarted { .. }
            )),
            0
        );
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::QuestionAsked { task, .. } if task == &info.lead
            )) >= 1
        );
        assert_eq!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )),
            0
        );
    }

    #[test]
    fn review_without_rules_keeps_the_default_fix_passes() {
        let mut world = World::new(
            REQUEST_THEN_APPROVE,
            "plan-sleep:lead,integrate-step:1.1,fix-script:review-fix",
            MEMBER_PLAIN,
            Some("[review]\nfix_passes = 0\n"),
            "",
        );
        world.start();
        let before = world.origin_main("b");
        world.run("b");
        let info = wait_team(&world);
        wait_item_done(&world, "the pull request of b to merge into main");
        assert_ne!(world.origin_main("b"), before);
        world.stop();

        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::Done { .. }), "{:?}", item.phase());
        assert_eq!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::FixPassStarted { .. }
            )),
            1,
            "the default fix_passes starts a fix pass for b"
        );
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )) >= 1
        );
        assert!(state.find_task(&info.lead).unwrap().member.open_question().is_none());
    }

    #[test]
    fn merge_rules_of_a_refuse_to_start_a_conflict_pass() {
        let mut world = World::new(
            APPROVING,
            "plan-sleep:lead,integrate-step:1.1,sleep",
            MEMBER_PLAIN,
            Some("[merge]\nconflict_passes = 0\n"),
            "",
        );
        world.start();
        world.github.fake().answer_merges("octo/a", MergeAnswer::Refuse(405));
        world.run("a");
        let info = wait_team(&world);
        eventually("the merge failure notification of a", || {
            world
                .notifications()
                .iter()
                .any(|text| text.contains("could not be merged"))
        });
        world.stop();

        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::Approved { .. }), "{:?}", item.phase());
        assert_eq!(item.merge_passes(), 0);
        assert!(item.merge_conflict().is_none(), "{:?}", item.merge_conflict());
        assert!(state.find_task(&info.lead).unwrap().member.open_question().is_none());
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullApproved { .. }
            )) >= 1
        );
        assert_eq!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )),
            0
        );
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::Notified { title, body, .. }
                    if title.contains("could not be merged") || body.contains("could not be merged")
            )) >= 1
        );
    }

    #[test]
    fn merge_without_rules_keeps_the_default_conflict_passes() {
        let mut world = World::new(
            APPROVING,
            "plan-sleep:lead,integrate-step:1.1,fix-script:merge-base-step",
            MEMBER_PLAIN,
            Some("[merge]\nconflict_passes = 0\n"),
            "",
        );
        world.start();
        world.github.fake().answer_merges("octo/b", MergeAnswer::Refuse(405));
        world.run("b");
        let info = wait_team(&world);
        eventually("the lead of b to be sent to merge the base", || {
            world
                .with_item(|item| {
                    item.merge_passes() == 1 && matches!(item.merge_conflict(), Some(MergeConflict::MergingBase { .. }))
                })
                .unwrap_or(false)
        });
        assert!(
            !world
                .notifications()
                .iter()
                .any(|text| text.contains("could not be merged")),
            "a conflict pass tells no merge failure: {:?}",
            world.notifications()
        );
        world.github.fake().answer_merges("octo/b", MergeAnswer::Allow);
        world.move_base("b");
        std::fs::write(world.worktree("b", &info.lead).join(".fake-base-ready"), "").unwrap();
        eventually("the pull request of b to merge after the conflict pass", || {
            world
                .with_item(|item| matches!(item.phase(), ItemPhase::Done { .. }))
                .unwrap_or(false)
        });
        world.stop();

        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::Done { .. }), "{:?}", item.phase());
        assert_eq!(item.merge_passes(), 1);
        assert!(item.merge_conflict().is_none());
        assert_eq!(
            world.github.fake().calls("PUT", "/repos/octo/b/pulls/1/merge").len(),
            2,
            "the refused merge and the merge tried again"
        );
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )) >= 1
        );
    }

    #[test]
    fn publish_rules_of_a_ask_the_human_on_the_first_failure() {
        let mut world = World::new(APPROVING, LEAD_PLAIN, MEMBER_PLAIN, Some("[publish]\ntries = 0\n"), "");
        world.start();
        world.github.fake().fail_calls_to("POST", "/repos/octo/a/pulls", 500);
        world.run("a");
        let info = wait_team(&world);
        eventually("the human to be asked about the failed publication of a", || {
            lead_has_open_question(&world, &info)
                && world
                    .with_item(|item| item.publish_question().is_some())
                    .unwrap_or(false)
        });
        world.stop();

        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert_eq!(item.publish_tries(), 1);
        assert!(item.publish_question().is_some());
        assert_eq!(item.publish_question_task(), Some(&info.lead));
        assert!(
            world
                .home
                .join("records")
                .join(info.lead.as_str())
                .join("questions-1.md")
                .is_file()
        );
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::QuestionAsked { task, .. } if task == &info.lead
            )) >= 1
        );
        assert_eq!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullOpened { .. }
            )),
            0
        );
    }

    #[test]
    fn publish_without_rules_keeps_the_default_tries() {
        let mut world = World::new(APPROVING, LEAD_PLAIN, MEMBER_PLAIN, Some("[publish]\ntries = 0\n"), "");
        world.start();
        world.github.fake().fail_calls_to("POST", "/repos/octo/b/pulls", 500);
        world.run("b");
        let info = wait_team(&world);
        eventually("the first publication attempt of b to be recorded", || {
            world.with_item(|item| item.publish_tries() == 1).unwrap_or(false)
        });
        world.stop();

        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert_eq!(item.publish_tries(), 1);
        assert!(item.publish_question().is_none(), "{:?}", item.publish_question());
        assert!(!lead_has_open_question(&world, &info));
        assert!(
            !world
                .home
                .join("records")
                .join(info.lead.as_str())
                .join("questions-1.md")
                .exists()
        );
        assert_eq!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::QuestionAsked { .. }
            )),
            0
        );
        assert!(
            world
                .notifications()
                .iter()
                .any(|text| text.contains("could not be published"))
        );
    }

    #[test]
    fn findings_rules_of_a_disable_delivery() {
        let mut world = World::new(
            APPROVING,
            LEAD_PLAIN,
            MEMBER_PLAIN,
            Some("[findings]\nkeep_days = 0\n"),
            "",
        );
        write_finding(&world, "a");
        world.start();
        let before = world.origin_main("a");
        world.run("a");
        let info = wait_team(&world);
        wait_item_done(&world, "the pull request of a to merge into main");
        assert_ne!(world.origin_main("a"), before);
        world.stop();

        let prompt = std::fs::read_to_string(world.recorded_prompt("a", &info.member, 1)).unwrap();
        assert!(
            !prompt.contains("## Findings of other agents"),
            "findings delivered to a under keep_days = 0"
        );
        assert_eq!(
            prompt.matches("Use the checked helper").count(),
            0,
            "finding text delivered to a under keep_days = 0"
        );
        assert!(
            !world
                .home
                .join("records")
                .join(info.member.as_str())
                .join("findings-shown.json")
                .exists()
        );
        assert_eq!(
            world
                .daemon_logs()
                .iter()
                .filter(|row| row.event() == LogEvent::FindingsShown)
                .count(),
            0
        );
    }

    #[test]
    fn findings_without_rules_keep_the_default_delivery() {
        let mut world = World::new(
            APPROVING,
            LEAD_PLAIN,
            MEMBER_PLAIN,
            Some("[findings]\nkeep_days = 0\n"),
            "",
        );
        write_finding(&world, "b");
        world.start();
        let before = world.origin_main("b");
        world.run("b");
        let info = wait_team(&world);
        wait_item_done(&world, "the pull request of b to merge into main");
        assert_ne!(world.origin_main("b"), before);
        world.stop();

        let prompt = std::fs::read_to_string(world.recorded_prompt("b", &info.member, 1)).unwrap();
        assert!(
            prompt.contains("## Findings of other agents on the files of your work"),
            "{prompt}"
        );
        assert!(prompt.contains("Use the checked helper"), "{prompt}");
        let shown: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                world
                    .home
                    .join("records")
                    .join(info.member.as_str())
                    .join("findings-shown.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(shown, json!({"shown": ["F-1"]}));
        let logs = world.daemon_logs();
        let row = logs
            .iter()
            .find(|row| row.event() == LogEvent::FindingsShown && row.task() == Some(&info.member))
            .expect("the findings shown event");
        assert_eq!(row.fields().get("ids"), Some(&json!("[\"F-1\"]")));
        assert_eq!(row.fields().get("scores"), Some(&json!("[3]")));
    }

    #[test]
    fn security_rules_of_a_enable_the_check() {
        let mut world = World::new(
            APPROVING,
            LEAD_PLAIN,
            MEMBER_PLAIN,
            Some("[security]\ncheck = \"always\"\n"),
            "",
        );
        world.start();
        let before = world.origin_main("a");
        world.run("a");
        let info = wait_team(&world);
        wait_item_done(&world, "the pull request of a to merge after the security check");
        assert_ne!(world.origin_main("a"), before);
        world.stop();

        assert_eq!(
            world.checker_runs(),
            1,
            "the checker runs once for the approved tip of a"
        );
        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::Done { .. }), "{:?}", item.phase());
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )) >= 1
        );
    }

    #[test]
    fn security_without_rules_keeps_the_check_off() {
        let mut world = World::new(
            APPROVING,
            LEAD_PLAIN,
            MEMBER_PLAIN,
            Some("[security]\ncheck = \"always\"\n"),
            "",
        );
        world.start();
        let before = world.origin_main("b");
        world.run("b");
        let info = wait_team(&world);
        wait_item_done(&world, "the pull request of b to merge into main");
        assert_ne!(world.origin_main("b"), before);
        world.stop();

        assert_eq!(world.checker_runs(), 0, "no checker runs for b with the check off");
        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::Done { .. }), "{:?}", item.phase());
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )) >= 1
        );
    }

    #[test]
    fn no_rules_directory_keeps_the_global_security_check() {
        let mut world = World::new(
            APPROVING,
            LEAD_PLAIN,
            MEMBER_PLAIN,
            None,
            "\n[security]\ncheck = \"always\"\n",
        );
        assert!(!world.home.join("rules").exists(), "the world has no rules directory");
        world.start();
        let before = world.origin_main("a");
        world.run("a");
        let info = wait_team(&world);
        wait_item_done(&world, "the pull request of a to merge after the global security check");
        assert_ne!(world.origin_main("a"), before);
        world.stop();

        assert_eq!(world.checker_runs(), 1);
        let state = world.state().unwrap();
        let item = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
        assert!(matches!(item.phase(), ItemPhase::Done { .. }), "{:?}", item.phase());
        assert!(
            event_count(&world, &info.team, |event| matches!(
                event,
                HistoryEvent::PullMerged { .. }
            )) >= 1
        );
    }

    #[test]
    fn review_rules_of_a_raise_min_first_full_reviews_for_team_formation() {
        let mut world = World::new(
            MEMBER_PLAIN,
            LEAD_PLAIN,
            MEMBER_PLAIN,
            Some("[review]\nmin_first_full_reviews = 3\n"),
            "",
        );
        let args = [
            "run",
            "claude-lead",
            "inv-1",
            "--coordinator",
            "claude-lead",
            "-f",
            "list.md",
        ];
        world.start();
        let refused = world.command("a").args(args).output().unwrap();
        assert!(
            !refused.status.success(),
            "a with min_first_full_reviews = 3 must refuse an investigator in the team: {}",
            stdout(&refused)
        );
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains("fewer than 3 outside it to review"),
            "the refusal names the required reviewers: {stderr}"
        );
        assert!(
            world.state().is_none_or(|state| state.teams().is_empty()),
            "no team is saved for a refused formation"
        );
        let allowed = world.command("b").args(args).output().unwrap();
        assert!(
            allowed.status.success(),
            "b keeps the default min_first_full_reviews: {}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        let info = wait_team(&world);
        world.stop();

        let state = world.state().unwrap();
        assert_eq!(state.teams().len(), 1);
        assert_eq!(state.team(&info.team).unwrap().repo().as_str(), "b");
    }
}
