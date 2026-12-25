//! End-to-end proof of the six lifecycle stages on a non-Rust repository of Markdown documents with a shell gate
//! (`crates/agent/tests/fixtures/docs-repo/`): `before_task_starts`, `before_pr_published`, `after_pr_published`,
//! `before_pr_merged`, `after_pr_merged`, and `before_task_closes` (rules check plus `## Acceptance` from the task
//! list). Uses a temporary `AGENTS_HOME`, `team-cli.sh`, the real `agentbus`, and the fake GitHub of the daemon tests.

/// The fake GitHub of the round tests, served against the scratch bare repository.
#[cfg(test)]
#[path = "../src/daemon/owner/rounds/tests/fake_github.rs"]
#[expect(
    dead_code,
    reason = "the fake serves many tests; this one uses its start, its address and its account"
)]
mod fake_github;

#[cfg(test)]
mod stages_docs_process {
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use agent_core::config::StageName;
    use agent_core::state::{Acceptance, AcceptanceBy, StageCheckOutcome, StageCheckRecord, State};
    use rustix::process::{Pid, Signal};

    use super::fake_github::{ACCOUNT, FakeGitHub};

    /// The longest any wait of this test lasts.
    const PATIENCE: Duration = Duration::from_secs(90);

    /// The placeholder in the fixture's `rules.toml` replaced with the test's marker directory path.
    const MARKERS_PLACEHOLDER: &str = "@MARKERS_DIR@";

    /// The plan of the member: its one step is done and names requirement `R1`.
    const MEMBER_PLAN: &str = "\
Update the documentation guide.

1. Guide
[x] 1.1 Add troubleshooting notes
    Files: docs/guide.md
    For: R1
    Check: exists docs/guide.md
";

    /// The plan of the lead: its one step is done once the member's item is integrated.
    const LEAD_PLAN: &str = "\
Integrate the documentation update.

1. Integration
[x] 1.1 Integrate the member's branch
    Files: docs/guide.md
    For: R1
    Check: exists docs/guide.md
";

    /// The fixture directory under `crates/agent/tests/fixtures/docs-repo`.
    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/docs-repo")
    }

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
            let binary = Path::new(env!("CARGO_TARGET_TMPDIR")).join("agentbus-under-test-of-stages-docs");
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

    /// Copies the tracked files of the docs-repo fixture (`README.md`, `docs/guide.md`, `check.sh`) into `dest`.
    fn copy_docs_repo_files(fixture: &Path, dest: &Path) {
        assert!(
            fixture.is_dir(),
            "docs-repo fixture directory must exist at {}",
            fixture.display()
        );
        std::fs::create_dir_all(dest.join("docs")).unwrap();
        std::fs::copy(fixture.join("README.md"), dest.join("README.md")).unwrap();
        std::fs::copy(fixture.join("docs/guide.md"), dest.join("docs/guide.md")).unwrap();
        let check_dest = dest.join("check.sh");
        std::fs::copy(fixture.join("check.sh"), &check_dest).unwrap();
        std::fs::set_permissions(&check_dest, std::fs::Permissions::from_mode(0o755)).unwrap();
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

    /// The fake GitHub served on a background thread against the bare origin repository.
    struct Github {
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Github {
        /// Starts the fake GitHub for the bare repository `origin` and returns its base URL.
        fn start(origin: &Path) -> (Self, String) {
            let (found, wait) = std::sync::mpsc::channel();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let origin = origin.to_owned();
            let thread = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let fake = FakeGitHub::start(&origin).await.unwrap();
                    found.send(fake.url()).unwrap();
                    stopped.await.unwrap();
                });
            });
            let url = wait.recv().unwrap();
            (
                Self {
                    stop: Some(stop),
                    thread: Some(thread),
                },
                url,
            )
        }
    }

    impl Drop for Github {
        fn drop(&mut self) {
            if let (Some(stop), Some(thread)) = (self.stop.take(), self.thread.take()) {
                stop.send(()).unwrap();
                thread.join().unwrap();
            }
        }
    }

    /// A temporary home and scratch `docs-repo` repository with a bare origin, fake GitHub, fake CLI, and rules file.
    struct World {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        origin: PathBuf,
        markers: PathBuf,
        daemon: Option<Child>,
        _github: Github,
    }

    impl World {
        /// Builds the scratch world from `crates/agent/tests/fixtures/docs-repo/`.
        fn new() -> Self {
            let fixture = fixture_dir();
            assert!(
                fixture.is_dir(),
                "docs-repo fixture directory must exist at {}",
                fixture.display()
            );
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            let markers = home.join("stage-markers");
            std::fs::create_dir_all(&markers).unwrap();

            let origin = root.join("octo/example.git");
            std::fs::create_dir_all(&origin).unwrap();
            git(&origin, &["init", "-q", "--bare", "-b", "main"]);

            let repo = root.join("example");
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
            copy_docs_repo_files(&fixture, &repo);
            std::fs::copy(fixture.join("list.md"), repo.join("list.md")).unwrap();
            git(&repo, &["add", "README.md", "docs/guide.md", "check.sh"]);
            git(&repo, &["commit", "-q", "-m", "Initial docs repository"]);
            git(&repo, &["push", "-q", "origin", "main"]);

            let (github, url) = Github::start(&origin);
            let mut config = String::new();
            for (name, kind, scenario) in [
                ("inv-r1", "investigators", "security-verdict:PASS"),
                ("inv-r2", "investigators", "security-verdict:PASS"),
                ("claude-lead", "agents", "plan-sleep:lead,script-done:lead-integrate"),
                ("claude-1", "agents", "script-done:member-work"),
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
                "[tiers]\nnormal = [\"claude-lead\", \"claude-1\"]\n\
                 [binaries]\nclaude = \"{}\"\nagentbus = \"{}\"\n\
                 [github]\napi_base = \"{url}\"\ntrusted_accounts = [\"{ACCOUNT}\"]\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"bash\", \"check.sh\"]\n\
                 [verify]\nsandbox = false\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/team-cli.sh")
                    .display(),
                agentbus_binary().display(),
            )
            .unwrap();
            std::fs::write(home.join("agents.toml"), config).unwrap();

            let secrets = home.join("secrets.toml");
            std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
            std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();

            std::fs::create_dir_all(home.join("rules")).unwrap();
            let raw_rules = std::fs::read_to_string(fixture.join("rules.toml")).unwrap();
            let rendered_rules = raw_rules.replace(MARKERS_PLACEHOLDER, markers.to_str().unwrap());
            std::fs::write(home.join("rules/example.toml"), rendered_rules).unwrap();

            std::fs::create_dir_all(home.join("fake-plans")).unwrap();
            std::fs::write(home.join("fake-plans/member.md"), format!("{MEMBER_PLAN}\n")).unwrap();
            std::fs::write(home.join("fake-plans/lead.md"), format!("{LEAD_PLAN}\n")).unwrap();

            std::fs::create_dir_all(home.join("fake-scripts")).unwrap();
            let member_script = format!(
                "#!/usr/bin/env bash\nset -euo pipefail\n\
                 mkdir -p .agent\n\
                 cp \"{home}/fake-plans/member.md\" .agent/plan.md\n\
                 printf '\\n## Troubleshooting\\n\\nSee [the overview](../README.md) for setup details.\\n' >> docs/guide.md\n\
                 git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false add docs/guide.md\n\
                 git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \
                   -m 'Add troubleshooting section to guide' -m 'Step: 1.1'\n\
                 \"{agent_bin}\" gate > /dev/null 2>&1\n",
                home = home.display(),
                agent_bin = env!("CARGO_BIN_EXE_agent"),
            );
            std::fs::write(home.join("fake-scripts/member-work.sh"), member_script).unwrap();

            let lead_script = format!(
                "#!/usr/bin/env bash\nset -euo pipefail\n\
                 current=$(git rev-parse --abbrev-ref HEAD)\n\
                 for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do\n\
                   [[ \"$other\" == \"$current\" ]] || git -c user.name=Fake -c user.email=fake@example.com \
                     -c commit.gpgsign=false merge --no-edit -m \"Integrate $other\" -m 'Step: 1.1' \"$other\" > /dev/null\n\
                 done\n\
                 \"{agent_bin}\" gate > /dev/null 2>&1\n",
                agent_bin = env!("CARGO_BIN_EXE_agent"),
            );
            std::fs::write(home.join("fake-scripts/lead-integrate.sh"), lead_script).unwrap();

            Self {
                _dir: dir,
                home,
                repo,
                origin,
                markers,
                daemon: None,
                _github: github,
            }
        }

        /// Starts the daemon and waits until its socket exists.
        fn start(&mut self) {
            let socket = self.home.join("agent.sock");
            let daemon = self
                .command()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            self.daemon = Some(daemon);
            eventually("the daemon socket", || socket.exists());
        }

        /// Stops the daemon with `signal` and waits for it to exit.
        fn end(&mut self, signal: Signal) {
            if let Some(mut daemon) = self.daemon.take() {
                let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, signal).unwrap();
                daemon.wait().unwrap();
            }
        }

        /// Builds an `agent` command pointing at this scratch repository and home.
        fn command(&self) -> Command {
            let mut agent = Command::new(env!("CARGO_BIN_EXE_agent"));
            agent.current_dir(&self.repo).env("AGENTS_HOME", &self.home);
            agent
        }

        /// Starts the team on `list.md` and asserts that `agent run` succeeded.
        fn run(&self) {
            let output = self
                .command()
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
            assert!(
                output.status.success(),
                "agent run failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        /// Reads and parses `state.json` if it exists and is complete.
        fn load_state(&self) -> Option<State> {
            let text = std::fs::read_to_string(self.home.join("state.json")).ok()?;
            State::from_json(&text).ok()
        }

        /// Reads and parses `records/<task>/stages.json` if it exists.
        fn load_stage_records(&self, task: &str) -> Vec<StageCheckRecord> {
            let path = self.home.join("records").join(task).join("stages.json");
            let Ok(text) = std::fs::read_to_string(&path) else {
                return Vec::new();
            };
            serde_json::from_str(&text).unwrap_or_default()
        }

        /// The commit that `main` of the bare origin points at.
        fn origin_main(&self) -> String {
            let output = Command::new("git")
                .arg("--git-dir")
                .arg(&self.origin)
                .args(["rev-parse", "main"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            stdout(&output).trim().to_owned()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            self.end(Signal::TERM);
        }
    }

    #[test]
    fn a_documents_repository_passes_all_six_stages_to_done() {
        let mut world = World::new();
        world.start();
        let before = world.origin_main();
        world.run();

        eventually("the team accepted and all five stage-lane stages recorded", || {
            if world.origin_main() == before {
                return false;
            }
            let Some(state) = world.load_state() else {
                return false;
            };
            let Some(team) = state.teams().first() else {
                return false;
            };
            if !matches!(
                team.acceptance(),
                Some(Acceptance::Accepted {
                    by: AcceptanceBy::Checks,
                    ..
                })
            ) {
                return false;
            }
            let Some(lead) = team.crew().coordinator() else {
                return false;
            };
            let records = world.load_stage_records(lead.task().as_str());
            [
                StageName::BeforeTaskStarts,
                StageName::AfterPrPublished,
                StageName::BeforePrMerged,
                StageName::AfterPrMerged,
                StageName::BeforeTaskCloses,
            ]
            .into_iter()
            .all(|stage| {
                records
                    .iter()
                    .any(|record| record.stage == stage && record.outcome == StageCheckOutcome::Passed)
            })
        });

        let state = world.load_state().expect("state.json must be readable");
        let team = state.teams().first().expect("one team must exist");
        let lead = team.crew().coordinator().expect("team must have a coordinator");
        let records = world.load_stage_records(lead.task().as_str());

        for (stage, expected_check) in [
            (StageName::BeforeTaskStarts, "start-mark"),
            (StageName::AfterPrPublished, "published-mark"),
            (StageName::BeforePrMerged, "merge-mark"),
            (StageName::AfterPrMerged, "merged-mark"),
            (StageName::BeforeTaskCloses, "close-mark"),
            (StageName::BeforeTaskCloses, "docs-gate"),
        ] {
            let found = records
                .iter()
                .find(|record| record.stage == stage && record.check.as_str() == expected_check);
            let stage_name = stage.as_str();
            let record = found.unwrap_or_else(|| {
                panic!("missing stage record for {stage_name}/{expected_check}; records: {records:#?}")
            });
            assert_eq!(
                record.outcome,
                StageCheckOutcome::Passed,
                "{stage_name}/{expected_check}"
            );
            assert_eq!(record.exit_code, Some(0), "{stage_name}/{expected_check}");
        }

        let gate_record_path = world.home.join("records").join(lead.task().as_str()).join("gate.json");
        let gate_record: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&gate_record_path).unwrap()).unwrap();
        let gate_log_path = gate_record["result"]["log"]
            .as_str()
            .expect("gate.json must record the gate log path");
        let gate_log = std::fs::read_to_string(gate_log_path).unwrap();
        assert!(
            gate_log.contains("== before_pr_published check publish-mark =="),
            "expected before_pr_published header in gate log:\n{gate_log}"
        );

        for stage in StageName::ALL {
            let marker = world.markers.join(stage.as_str());
            assert!(
                marker.is_file(),
                "expected marker file for stage {} at {}",
                stage.as_str(),
                marker.display()
            );
        }
    }

    #[test]
    fn docs_repo_check_script_rejects_long_markdown_line() {
        let dir = tempfile::tempdir().unwrap();
        copy_docs_repo_files(&fixture_dir(), dir.path());
        let long_line = "a".repeat(201);
        let guide = dir.path().join("docs/guide.md");
        let mut text = std::fs::read_to_string(&guide).unwrap();
        writeln!(text, "\n{long_line}").unwrap();
        std::fs::write(&guide, text).unwrap();

        let output = Command::new("bash")
            .arg("check.sh")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "check.sh must fail when a Markdown file has a line over 200 characters"
        );
    }

    #[test]
    fn docs_repo_check_script_rejects_broken_relative_link() {
        let dir = tempfile::tempdir().unwrap();
        copy_docs_repo_files(&fixture_dir(), dir.path());
        let guide = dir.path().join("docs/guide.md");
        let mut text = std::fs::read_to_string(&guide).unwrap();
        writeln!(text, "\nSee [missing page](./missing.md) for details.").unwrap();
        std::fs::write(&guide, text).unwrap();

        let output = Command::new("bash")
            .arg("check.sh")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "check.sh must fail when a Markdown file has a broken relative link"
        );
    }

    impl World {
        /// Replaces the check of `stage` named `check_name` in `rules/example.toml` with a shell command `command`.
        fn fail_stage(&self, stage: StageName, check_name: &str, command: &str) {
            let path = self.home.join("rules/example.toml");
            let text = std::fs::read_to_string(&path).unwrap();
            let quoted_cmd = serde_json::to_string(command).unwrap();
            let stage_header = format!("{} = [", stage.as_str());
            let mut in_stage = false;
            let mut replaced = false;
            let mut out = String::with_capacity(text.len() + command.len());
            for line in text.lines() {
                if line.trim() == stage_header {
                    in_stage = true;
                    writeln!(out, "{line}").unwrap();
                    continue;
                }
                if in_stage && line.trim() == "]" {
                    in_stage = false;
                    writeln!(out, "{line}").unwrap();
                    continue;
                }
                if in_stage && line.contains(&format!("name = \"{check_name}\"")) {
                    writeln!(
                        out,
                        "  {{ name = \"{check_name}\", run = [\"sh\", \"-c\", {quoted_cmd}] }},"
                    )
                    .unwrap();
                    replaced = true;
                } else {
                    writeln!(out, "{line}").unwrap();
                }
            }
            assert!(
                replaced,
                "did not find check {check_name} in stage {} of {}",
                stage.as_str(),
                path.display()
            );
            std::fs::write(&path, out).unwrap();
        }

        /// Appends `,sleep` to the fake CLI scenarios so a woken fix pass sleeps cleanly instead of looping.
        fn append_sleep_after_scenarios(&self) {
            let path = self.home.join("agents.toml");
            let text = std::fs::read_to_string(&path).unwrap();
            let updated = text
                .replace(
                    "\"plan-sleep:lead,script-done:lead-integrate\"",
                    "\"plan-sleep:lead,script-done:lead-integrate,sleep\"",
                )
                .replace("\"script-done:member-work\"", "\"script-done:member-work,sleep\"");
            assert_ne!(updated, text, "agents.toml scenarios were not updated");
            std::fs::write(&path, updated).unwrap();
        }

        /// Runs `agent run` on `list.md` and returns its raw output without asserting success.
        fn run_raw(&self) -> Output {
            self.command()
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
                .unwrap()
        }

        /// Reads every notification file currently under `AGENTS_HOME/notifications/`.
        fn read_notifications(&self) -> Vec<String> {
            let dir = self.home.join("notifications");
            let Ok(entries) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_file())
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .collect()
        }

        /// Reads every `questions-*.md` file currently under `AGENTS_HOME/records/<task>/`.
        fn read_questions(&self, task: &str) -> Vec<String> {
            let dir = self.home.join("records").join(task);
            let Ok(entries) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.file_name().to_str().is_some_and(|name| {
                        name.starts_with("questions-")
                            && Path::new(name)
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    })
                })
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .collect()
        }

        /// Reads any `fix-pass-*-findings.md` file recorded under `AGENTS_HOME/records/*/`.
        fn read_any_fix_pass_findings(&self) -> Vec<String> {
            let dir = self.home.join("records");
            let Ok(tasks) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            let mut found = Vec::new();
            for task_entry in tasks.filter_map(Result::ok) {
                let Ok(files) = std::fs::read_dir(task_entry.path()) else {
                    continue;
                };
                for file in files.filter_map(Result::ok) {
                    if file
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with("fix-pass-") && name.ends_with("-findings.md"))
                        && let Ok(text) = std::fs::read_to_string(file.path())
                    {
                        found.push(text);
                    }
                }
            }
            found
        }
    }

    #[test]
    fn docs_before_task_starts_failure_refuses_the_run() {
        let mut world = World::new();
        world.fail_stage(
            StageName::BeforeTaskStarts,
            "start-mark",
            "echo docs-start-boom; exit 3",
        );
        world.start();

        let output = world.run_raw();

        assert_eq!(
            output.status.code(),
            Some(1),
            "expected exit 1, got {:?}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(err.contains("start-mark"), "stderr must name the check:\n{err}");
        assert!(err.contains("before_task_starts"), "stderr must name the stage:\n{err}");
        assert!(
            err.contains("docs-start-boom"),
            "stderr must include the check output:\n{err}"
        );
        assert!(
            world.load_state().is_none_or(|state| state.teams().is_empty()),
            "no team may be created when before_task_starts fails"
        );
        assert!(
            std::fs::read_dir(world.home.join("tasks")).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                || std::fs::read_dir(world.home.join("tasks")).unwrap().next().is_none(),
            "no task directory may be created when before_task_starts fails"
        );
        assert!(
            std::fs::read_dir(world.home.join("worktrees")).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                || std::fs::read_dir(world.home.join("worktrees"))
                    .unwrap()
                    .next()
                    .is_none(),
            "no worktree may be created when before_task_starts fails"
        );
    }

    #[test]
    fn docs_before_pr_published_failure_fails_the_gate() {
        let mut world = World::new();
        world.fail_stage(
            StageName::BeforePrPublished,
            "publish-mark",
            "echo docs-publish-boom; exit 4",
        );
        world.append_sleep_after_scenarios();
        let member_script = format!(
            "#!/usr/bin/env bash\nset -euo pipefail\n\
             mkdir -p .agent\n\
             cp \"{home}/fake-plans/member.md\" .agent/plan.md\n\
             printf '\\n## Troubleshooting\\n\\nSee [the overview](../README.md) for setup details.\\n' >> docs/guide.md\n\
             git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false add docs/guide.md\n\
             git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \
               -m 'Add troubleshooting section to guide' -m 'Step: 1.1'\n\
             set +e\n\
             \"{agent_bin}\" gate > \"{home}/member-gate-out.txt\" 2>&1\n\
             rc=$?\n\
             set -e\n\
             printf '%s\\n' \"$rc\" > \"{home}/member-gate-rc.txt\"\n",
            home = world.home.display(),
            agent_bin = env!("CARGO_BIN_EXE_agent"),
        );
        std::fs::write(world.home.join("fake-scripts/member-work.sh"), member_script).unwrap();

        world.start();
        let before = world.origin_main();
        world.run();

        let rc_path = world.home.join("member-gate-rc.txt");
        eventually("member gate exit code written", || rc_path.is_file());

        let rc = std::fs::read_to_string(&rc_path).unwrap();
        assert_ne!(
            rc.trim(),
            "0",
            "agent gate must exit non-zero when before_pr_published fails"
        );
        let gate_out = std::fs::read_to_string(world.home.join("member-gate-out.txt")).unwrap();
        assert!(
            gate_out.contains("publish-mark"),
            "agent gate output must name publish-mark:\n{gate_out}"
        );
        assert!(
            gate_out.contains("docs-publish-boom"),
            "agent gate output must include check output:\n{gate_out}"
        );

        let state = world.load_state().expect("state.json must be readable");
        let team = state.teams().first().expect("one team must exist");
        let (_, member) = team
            .crew()
            .roster()
            .into_iter()
            .find(|(role, _)| *role == agent_core::kinds::Role::Member)
            .expect("member claude-1 must exist");
        let gate_record_path = world
            .home
            .join("records")
            .join(member.task().as_str())
            .join("gate.json");
        let gate_record: agent_core::state::GateRecord =
            serde_json::from_str(&std::fs::read_to_string(&gate_record_path).unwrap()).unwrap();
        assert_eq!(
            gate_record.result.outcome,
            agent_core::state::GateOutcome::Failed {
                exit_code: std::num::NonZero::new(4).unwrap(),
            }
        );
        assert_eq!(
            gate_record
                .result
                .check
                .as_ref()
                .map(agent_core::config::CheckName::as_str),
            Some("publish-mark")
        );
        let gate_log = std::fs::read_to_string(gate_record.result.log.as_path()).unwrap();
        assert!(
            gate_log.contains("== before_pr_published check publish-mark =="),
            "gate log must name before_pr_published check:\n{gate_log}"
        );
        assert!(
            gate_log.contains("docs-publish-boom"),
            "gate log must include check output:\n{gate_log}"
        );
        assert_eq!(world.origin_main(), before, "main must not advance when gate fails");
        assert!(
            !world.markers.join("after_pr_published").exists(),
            "after_pr_published must not run when gate fails"
        );
    }

    #[test]
    fn docs_after_pr_published_failure_sends_a_fix_pass() {
        let mut world = World::new();
        world.fail_stage(
            StageName::AfterPrPublished,
            "published-mark",
            "echo docs-published-boom; exit 5",
        );
        world.append_sleep_after_scenarios();
        world.start();
        let before = world.origin_main();
        world.run();

        eventually("after_pr_published failure sends a fix pass with its output", || {
            let Some(state) = world.load_state() else {
                return false;
            };
            let Some(team) = state.teams().first() else {
                return false;
            };
            let Some(item) = team.items().first() else {
                return false;
            };
            if item.review_requested_fix_passes() < 1 {
                return false;
            }
            world
                .read_any_fix_pass_findings()
                .iter()
                .any(|text| text.contains("published-mark") && text.contains("docs-published-boom"))
        });

        let state = world.load_state().expect("state.json must be readable");
        let team = state.teams().first().expect("one team must exist");
        let lead = team.crew().coordinator().expect("team must have a coordinator");
        let records = world.load_stage_records(lead.task().as_str());
        let record = records
            .iter()
            .find(|r| r.stage == StageName::AfterPrPublished && r.check.as_str() == "published-mark")
            .unwrap_or_else(|| panic!("missing after_pr_published record; records: {records:#?}"));
        assert_eq!(record.outcome, StageCheckOutcome::Failed);
        assert_eq!(record.exit_code, Some(5));

        let findings = world.read_any_fix_pass_findings();
        assert!(
            findings.iter().any(|text| text.contains("after_pr_published")
                && text.contains("published-mark")
                && text.contains("docs-published-boom")),
            "fix pass findings must carry the stage, check name, and output:\n{findings:#?}"
        );
        assert_eq!(
            world.origin_main(),
            before,
            "main must not advance when after_pr_published fails"
        );
    }

    #[test]
    fn docs_before_pr_merged_failure_holds_the_merge() {
        let mut world = World::new();
        world.fail_stage(StageName::BeforePrMerged, "merge-mark", "echo docs-merge-boom; exit 6");
        world.append_sleep_after_scenarios();
        world.start();
        let before = world.origin_main();
        world.run();

        eventually("before_pr_merged failure holds the merge and sends a fix pass", || {
            let Some(state) = world.load_state() else {
                return false;
            };
            let Some(team) = state.teams().first() else {
                return false;
            };
            let Some(item) = team.items().first() else {
                return false;
            };
            if item.review_requested_fix_passes() < 1 {
                return false;
            }
            world
                .read_any_fix_pass_findings()
                .iter()
                .any(|text| text.contains("merge-mark") && text.contains("docs-merge-boom"))
        });

        let state = world.load_state().expect("state.json must be readable");
        let team = state.teams().first().expect("one team must exist");
        let lead = team.crew().coordinator().expect("team must have a coordinator");
        let records = world.load_stage_records(lead.task().as_str());
        let record = records
            .iter()
            .find(|r| r.stage == StageName::BeforePrMerged && r.check.as_str() == "merge-mark")
            .unwrap_or_else(|| panic!("missing before_pr_merged record; records: {records:#?}"));
        assert_eq!(record.outcome, StageCheckOutcome::Failed);
        assert_eq!(record.exit_code, Some(6));

        let findings = world.read_any_fix_pass_findings();
        assert!(
            findings.iter().any(|text| text.contains("before_pr_merged")
                && text.contains("merge-mark")
                && text.contains("docs-merge-boom")),
            "fix pass findings must carry the stage, check name, and output:\n{findings:#?}"
        );
        assert_eq!(
            world.origin_main(),
            before,
            "before_pr_merged failure must hold the merge"
        );
        assert!(
            !world.markers.join("after_pr_merged").exists(),
            "after_pr_merged must not run while merge is held"
        );
    }

    #[test]
    fn docs_after_pr_merged_failure_notifies_only() {
        let mut world = World::new();
        world.fail_stage(StageName::AfterPrMerged, "merged-mark", "echo docs-merged-boom; exit 7");
        world.start();
        let before = world.origin_main();
        world.run();

        eventually("after_pr_merged failure notifies and team still closes", || {
            if world.origin_main() == before {
                return false;
            }
            let Some(state) = world.load_state() else {
                return false;
            };
            let Some(team) = state.teams().first() else {
                return false;
            };
            if !matches!(
                team.acceptance(),
                Some(Acceptance::Accepted {
                    by: AcceptanceBy::Checks,
                    ..
                })
            ) {
                return false;
            }
            let Some(lead) = team.crew().coordinator() else {
                return false;
            };
            let records = world.load_stage_records(lead.task().as_str());
            let failed = records.iter().any(|r| {
                r.stage == StageName::AfterPrMerged
                    && r.check.as_str() == "merged-mark"
                    && r.outcome == StageCheckOutcome::Failed
            });
            failed && world.read_notifications().iter().any(|n| n.contains("merged-mark"))
        });

        let state = world.load_state().expect("state.json must be readable");
        assert_eq!(
            state.teams().len(),
            1,
            "after_pr_merged notify-only failure must not create a follow-up team"
        );
        let team = state.teams().first().expect("one team must exist");
        let lead = team.crew().coordinator().expect("team must have a coordinator");
        let records = world.load_stage_records(lead.task().as_str());
        let record = records
            .iter()
            .find(|r| r.stage == StageName::AfterPrMerged && r.check.as_str() == "merged-mark")
            .unwrap_or_else(|| panic!("missing after_pr_merged record; records: {records:#?}"));
        assert_eq!(record.outcome, StageCheckOutcome::Failed);
        assert_eq!(record.exit_code, Some(7));

        let notices = world.read_notifications();
        assert!(
            notices
                .iter()
                .any(|n| n.contains("after_pr_merged") && n.contains("merged-mark")),
            "expected a notification naming after_pr_merged and merged-mark:\n{notices:#?}"
        );
        assert!(
            world.read_questions(lead.task().as_str()).is_empty(),
            "after_pr_merged notify-only failure must not ask the human"
        );
        assert!(
            matches!(
                team.acceptance(),
                Some(Acceptance::Accepted {
                    by: AcceptanceBy::Checks,
                    ..
                })
            ),
            "after_pr_merged notify-only failure must not block closing"
        );
    }

    #[test]
    fn docs_before_task_closes_failure_asks_the_human() {
        let mut world = World::new();
        world.fail_stage(
            StageName::BeforeTaskCloses,
            "close-mark",
            "echo docs-close-boom; exit 8",
        );
        world.start();
        let before = world.origin_main();
        world.run();

        eventually(
            "before_task_closes failure keeps team accepting and asks the human",
            || {
                if world.origin_main() == before {
                    return false;
                }
                let Some(state) = world.load_state() else {
                    return false;
                };
                let Some(team) = state.teams().first() else {
                    return false;
                };
                if !matches!(team.acceptance(), Some(Acceptance::Failed { .. })) {
                    return false;
                }
                let Some(lead) = team.crew().coordinator() else {
                    return false;
                };
                !world.read_questions(lead.task().as_str()).is_empty()
            },
        );

        let state = world.load_state().expect("state.json must be readable");
        let team = state.teams().first().expect("one team must exist");
        let lead = team.crew().coordinator().expect("team must have a coordinator");
        let records = world.load_stage_records(lead.task().as_str());
        let record = records
            .iter()
            .find(|r| r.stage == StageName::BeforeTaskCloses && r.check.as_str() == "close-mark")
            .unwrap_or_else(|| panic!("missing before_task_closes record; records: {records:#?}"));
        assert_eq!(record.outcome, StageCheckOutcome::Failed);
        assert_eq!(record.exit_code, Some(8));

        let Some(Acceptance::Failed { checks, .. }) = team.acceptance() else {
            panic!("expected Acceptance::Failed, got {:?}", team.acceptance());
        };
        assert!(
            checks.iter().any(|c| c.as_str() == "close-mark"),
            "Acceptance::Failed must list close-mark: {checks:?}"
        );

        let questions = world.read_questions(lead.task().as_str());
        assert!(
            questions
                .iter()
                .any(|q| q.contains("close-mark") && q.contains("docs-close-boom")),
            "question file must name close-mark and include its output:\n{questions:#?}"
        );
    }
}
