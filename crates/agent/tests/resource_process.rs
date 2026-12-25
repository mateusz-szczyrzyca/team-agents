//! `agent resource run` as a process: a daemon in a temporary `AGENTS_HOME` with two tasks on a scratch repository and
//! a shared device declared by a rules file. The device is a plain file in the temporary home, so that the commands
//! can write to it and the tests can read what they wrote.

#[cfg(test)]
mod resource_process {
    use std::ffi::OsStr;
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal};

    /// The longest any wait of these tests lasts, apart from the holds and waits of the lock, which are minutes.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// The exit code of `agent resource run` when the command ran past its hold.
    const TIMED_OUT: i32 = 124;

    /// The exit code of `agent resource run` when the request was refused, or the caller waited past its wait.
    const REFUSED: i32 = 75;

    fn agent() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    /// Stand-in CLI for sandboxed `writes`-mode runs: records `.fake-runs` and `AGENT_RUN_TOKEN`, then sleeps.
    const FAKE_CLAUDE_SCRIPT: &str = "\
#!/usr/bin/env sh
set -eu
name=\"\"
home=\"\"
session=\"\"
while [ $# -gt 0 ]; do
  case \"$1\" in
    --as) name=\"$2\"; shift ;;
    --home) home=\"$2\"; shift ;;
    --session-id|--resume) session=\"$2\"; shift ;;
  esac
  shift
done
printf '1\\n' > .fake-runs
printf 'AGENT_RUN_TOKEN=%s\\nAGENT_RUN_TASK=%s\\n' \"${AGENT_RUN_TOKEN:-}\" \"${AGENT_RUN_TASK:-}\" > \"$home/env-seen-$name.txt\"
while [ -f \"$home/hold-$name\" ]; do sleep 0.1; done
printf '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"%s\",\"model\":\"fake-model\"}\\n' \"$session\"
printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Nothing to do now.\\\\nSTATUS: SLEEPING\",\"session_id\":\"%s\"}\\n' \"$session\"
";

    /// The `agentbus` built from `agentbus/`, once for all the tests of this file.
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
            let binary = Path::new(env!("CARGO_TARGET_TMPDIR")).join("agentbus-under-test-of-resource-run");
            let built = Command::new("go")
                .arg("build")
                .arg("-o")
                .arg(&binary)
                .arg(".")
                .current_dir(&source)
                .output()
                .unwrap();
            assert!(
                built.status.success(),
                "go build of {source:?} failed: {}",
                String::from_utf8_lossy(&built.stderr)
            );
            binary
        })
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

    /// A home with a scratch repository `example`, two agents that report their run token, a device declared as a
    /// file, and a daemon.
    struct World {
        _dir: tempfile::TempDir,
        home: PathBuf,
        env_dir: PathBuf,
        repo: PathBuf,
        device: PathBuf,
        daemon: Option<Child>,
    }

    impl World {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            let env_dir = root.join("env-seen");
            let claude_config = root.join("claude-config");
            let fake_cli = root.join("fake-claude.sh");
            std::fs::create_dir(&home).unwrap();
            std::fs::create_dir(&env_dir).unwrap();
            std::fs::create_dir(&claude_config).unwrap();
            std::fs::write(&fake_cli, FAKE_CLAUDE_SCRIPT).unwrap();
            std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut config = format!(
                "[accounts.claude]\nowner = \"claude\"\n[accounts.claude.env]\nCLAUDE_CONFIG_DIR = \"{cc}\"\n\
                 [accounts.inv]\nowner = \"inv\"\n[accounts.inv.env]\nCLAUDE_CONFIG_DIR = \"{cc}\"\n",
                cc = claude_config.display(),
            );
            for (name, table, account) in [
                ("inv-opus", "investigators", "inv"),
                ("inv-codex", "investigators", "inv"),
                ("inv-gemini", "investigators", "inv"),
                ("claude-1", "agents", "claude"),
                ("claude-2", "agents", "claude"),
            ] {
                write!(
                    config,
                    "[{table}.{name}]\ncli = \"claude\"\naccount = \"{account}\"\nargs = [\"--as\", \"{name}\", \"--home\", \"{env_dir}\"]\n",
                    env_dir = env_dir.display(),
                )
                .unwrap();
            }
            let repo = root.join("example");
            write!(
                config,
                "[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\", \"claude-2\"]\n[binaries]\nclaude = \"{}\"\nagentbus = \"{}\"\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[sandbox]\nmode = \"writes\"\nextra_writable = [\"{}\"]\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                fake_cli.display(),
                agentbus_binary().display(),
                env_dir.display(),
            )
            .unwrap();
            std::fs::write(home.join("agents.toml"), config).unwrap();
            let device = home.join("fake-device");
            std::fs::write(&device, "").unwrap();
            let rules = format!(
                "[resources.rp2350]\ndevices = [\"{device}\"]\nhold_minutes = 3\nwait_minutes = 1\n\n\
                 [resources.dead]\ndevices = [\"{missing}\"]\n",
                device = device.display(),
                missing = home.join("no-such-device").display(),
            );
            std::fs::create_dir(home.join("rules")).unwrap();
            std::fs::write(home.join("rules/example.toml"), rules).unwrap();
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            let origin = root.join("remote/example.git");
            std::fs::create_dir_all(&origin).unwrap();
            git(&origin, &["init", "-q", "--bare", "-b", "main"]);
            git(
                &repo,
                &[
                    "config",
                    &format!("url.{}.insteadOf", origin.to_str().unwrap()),
                    "https://example.com/org/example.git",
                ],
            );
            git(
                &repo,
                &["remote", "add", "origin", "https://example.com/org/example.git"],
            );
            std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
            git(&repo, &["add", "README.md"]);
            git(&repo, &["commit", "-q", "-m", "First"]);
            git(&repo, &["push", "-q", "origin", "main"]);
            Self {
                _dir: dir,
                home,
                env_dir,
                repo,
                device,
                daemon: None,
            }
        }

        fn start(&mut self) {
            let daemon = agent()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", &self.home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let socket = self.home.join("agent.sock");
            eventually("the socket", || socket.exists());
            self.daemon = Some(daemon);
        }

        /// Replaces the sandbox mode in `agents.toml` before starting the daemon.
        fn set_sandbox_mode(&self, mode: &str) {
            let path = self.home.join("agents.toml");
            let text = std::fs::read_to_string(&path).unwrap();
            let updated = text.replace("mode = \"writes\"", &format!("mode = \"{mode}\""));
            std::fs::write(&path, updated).unwrap();
        }

        /// Starts the daemon with one extra environment variable set on the daemon process.
        fn start_with_env(&mut self, key: &str, value: &str) {
            let daemon = agent()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", &self.home)
                .env(key, value)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let socket = self.home.join("agent.sock");
            eventually("the socket", || socket.exists());
            self.daemon = Some(daemon);
        }

        /// Runs `agent` with `args` in `dir`.
        fn agent_in(&self, dir: &Path, args: &[&str]) -> Command {
            let mut command = agent();
            command.args(args).current_dir(dir).env("AGENTS_HOME", &self.home);
            command
        }

        /// Starts a solo task of `agent_name` and returns its ID and its worktree, once its first run has run and the
        /// task waits.
        fn solo(&self, agent_name: &str) -> (String, PathBuf) {
            let output = self
                .agent_in(&self.repo, &["run", agent_name, "Fix the typo."])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", stderr(&output));
            let text = stdout(&output);
            let line = text.lines().nth(1).unwrap();
            let task = line.split_whitespace().next().unwrap().to_owned();
            let worktree = PathBuf::from(line.split_whitespace().last().unwrap());
            eventually("the stand-in to run", || worktree.join(".fake-runs").is_file());
            eventually("the task to wait", || {
                let status = self.agent_in(&self.repo, &["status", "--task"]).output().unwrap();
                stdout(&status)
                    .lines()
                    .any(|line| line.contains(&task) && line.contains("waiting"))
            });
            git(&worktree, &["clean", "-fdq"]);
            (task, worktree)
        }

        /// Starts a solo task of `agent_name` and waits until its run writes its token while staying alive.
        fn solo_running(&self, agent_name: &str) -> (String, PathBuf) {
            std::fs::write(self.env_dir.join(format!("hold-{agent_name}")), "").unwrap();
            let output = self
                .agent_in(&self.repo, &["run", agent_name, "Fix the typo."])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", stderr(&output));
            let text = stdout(&output);
            let line = text.lines().nth(1).unwrap();
            let task = line.split_whitespace().next().unwrap().to_owned();
            let worktree = PathBuf::from(line.split_whitespace().last().unwrap());
            let env_file = self.env_dir.join(format!("env-seen-{agent_name}.txt"));
            eventually("the stand-in to write its token", || env_file.is_file());
            (task, worktree)
        }

        /// The run token that the first run of `task` was given, which the stand-in wrote to the home.
        fn run_token_of(&self, agent_name: &str) -> String {
            let seen = std::fs::read_to_string(self.env_dir.join(format!("env-seen-{agent_name}.txt"))).unwrap();
            seen.lines()
                .find_map(|line| line.strip_prefix("AGENT_RUN_TOKEN="))
                .unwrap()
                .to_owned()
        }

        /// The command line of `agent resource run NAME -- COMMAND…` in `dir`.
        fn resource_run<S: AsRef<OsStr>>(&self, dir: &Path, name: &str, command: &[S]) -> Command {
            let mut run = agent();
            run.arg("resource")
                .arg("run")
                .arg(name)
                .arg("--")
                .args(command)
                .current_dir(dir)
                .env("AGENTS_HOME", &self.home);
            run
        }

        /// Stops the running daemon cleanly with `SIGTERM` and waits for it to exit.
        fn stop(&mut self) {
            if let Some(mut daemon) = self.daemon.take() {
                let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, Signal::TERM).unwrap();
                daemon.wait().unwrap();
            }
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            if let Some(mut daemon) = self.daemon.take() {
                let pid = Pid::from_raw(i32::try_from(daemon.id()).unwrap()).unwrap();
                rustix::process::kill_process(pid, Signal::TERM).unwrap();
                daemon.wait().unwrap();
            }
        }
    }

    /// Calls `check` until it returns true, for at most [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stdout(output: &Output) -> String {
        String::from_utf8(output.stdout.clone()).unwrap()
    }

    fn stderr(output: &Output) -> String {
        String::from_utf8(output.stderr.clone()).unwrap()
    }

    /// The exit code of a finished `agent` process; a process killed by a signal has none, which fails the test.
    fn code_of(output: &Output) -> i32 {
        output
            .status
            .code()
            .unwrap_or_else(|| panic!("killed by a signal: {}", stderr(output)))
    }

    /// The lines the device holds: what the commands of the tests wrote to it, in order.
    fn device_lines(world: &World) -> Vec<String> {
        std::fs::read_to_string(&world.device)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// A command that writes `start MARK` and `end MARK` to the device, `sleep` seconds apart.
    fn writes_then_sleeps(device: &Path, mark: &str, seconds: &str) -> Vec<String> {
        vec![
            "sh".to_owned(),
            "-c".to_owned(),
            format!("echo start \"$2\" >> \"$1\"; sleep {seconds}; echo end \"$2\" >> \"$1\""),
            "sh".to_owned(),
            device.display().to_string(),
            mark.to_owned(),
        ]
    }

    #[test]
    fn two_tasks_use_one_device_one_after_the_other() {
        let mut world = World::new();
        world.start();
        let (_, first) = world.solo("claude-1");
        let (_, second) = world.solo("claude-2");
        let one = world
            .resource_run(&first, "rp2350", &writes_then_sleeps(&world.device, "first", "2"))
            .spawn()
            .unwrap();
        let two = world
            .resource_run(&second, "rp2350", &writes_then_sleeps(&world.device, "second", "2"))
            .spawn()
            .unwrap();
        let one = one.wait_with_output().unwrap();
        let two = two.wait_with_output().unwrap();
        assert_eq!(code_of(&one), 0, "{}", stderr(&one));
        assert_eq!(code_of(&two), 0, "{}", stderr(&two));
        let lines = device_lines(&world);
        assert_eq!(lines.len(), 4, "{lines:?}");
        // Whoever got the lock first ends before the other starts: the lines come in pairs.
        assert_eq!(
            lines[1].replace("end ", ""),
            lines[0].replace("start ", ""),
            "{lines:?}"
        );
        assert_eq!(
            lines[3].replace("end ", ""),
            lines[2].replace("start ", ""),
            "{lines:?}"
        );
        assert_ne!(lines[0], lines[2], "each task wrote its own pair: {lines:?}");
    }

    #[test]
    fn a_caller_past_wait_minutes_is_refused_with_75() {
        let mut world = World::new();
        world.start();
        let (_, first) = world.solo("claude-1");
        let (_, second) = world.solo("claude-2");
        // The holder keeps the device for 70 seconds, longer than the one minute the waiter waits in line.
        let holder = world.resource_run(&first, "rp2350", &["sleep", "70"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let waiter = world.resource_run(&second, "rp2350", &["true"]).output().unwrap();
        assert_eq!(code_of(&waiter), REFUSED, "{}", stderr(&waiter));
        assert!(stderr(&waiter).contains("wait"), "{}", stderr(&waiter));
        let holder = holder.wait_with_output().unwrap();
        assert_eq!(code_of(&holder), 0, "{}", stderr(&holder));
    }

    #[test]
    fn a_command_past_hold_minutes_is_stopped_and_the_lock_freed() {
        let mut world = World::new();
        world.start();
        let (_, first) = world.solo("claude-1");
        let (_, second) = world.solo("claude-2");
        // The hold of rp2350 is three minutes; a holder that sleeps past it is stopped at once and its lock freed.
        let started = Instant::now();
        let stopped = world
            .resource_run(&first, "rp2350", &["sleep", "600"])
            .output()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_secs(180), "stopped before its hold");
        assert_eq!(code_of(&stopped), TIMED_OUT, "{}", stderr(&stopped));
        let next = world.resource_run(&second, "rp2350", &["true"]).output().unwrap();
        assert_eq!(code_of(&next), 0, "{}", stderr(&next));
    }

    #[test]
    fn a_run_cannot_open_the_device_outside_the_command() {
        let mut world = World::new();
        world.start();
        let (task, worktree) = world.solo("claude-1");
        let rules = world.home.join("tasks").join(&task).join("sandbox-rules.json");
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(
            !text.contains(world.device.to_str().unwrap()),
            "the run's own sandbox lists a device: {text}"
        );
        // The run's rules file, used as a plain run would use it, cannot write the device.
        let attempt = agent()
            .arg("sandbox-exec")
            .arg("--rules")
            .arg(&rules)
            .arg("--")
            .args(["sh", "-c", &format!("echo intruder >> '{}'", world.device.display())])
            .current_dir(&worktree)
            .env("AGENTS_HOME", &world.home)
            .output()
            .unwrap();
        assert_ne!(code_of(&attempt), 0, "{}", stderr(&attempt));
        assert!(
            device_lines(&world).is_empty(),
            "the device was written outside the command"
        );
    }

    #[test]
    fn a_run_cannot_use_a_device_for_another_task() {
        let mut world = World::new();
        world.start();
        let (first_task, _) = world.solo_running("claude-1");
        let (_, second) = world.solo("claude-2");
        // The live credential of the first task asks for the second task's worktree: the daemon refuses it.
        let token = world.run_token_of("claude-1");
        let asked = world
            .resource_run(
                &second,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo intruder >> \"$1\"",
                    "sh",
                    world.device.to_str().unwrap(),
                ],
            )
            .env("AGENT_RUN_TOKEN", &token)
            .env("AGENT_RUN_TASK", &first_task)
            .env("AGENT_RUN_HOME", &world.home)
            .output()
            .unwrap();
        std::fs::remove_file(world.env_dir.join("hold-claude-1")).unwrap();
        assert_eq!(code_of(&asked), REFUSED, "{}", stderr(&asked));
        assert!(
            stderr(&asked).contains("only for the gate of its own task"),
            "{}",
            stderr(&asked)
        );
        assert!(device_lines(&world).is_empty(), "a run used the device of another task");
    }

    #[test]
    fn an_undeclared_or_unusable_resource_is_refused_at_once() {
        let mut world = World::new();
        world.start();
        let (_, worktree) = world.solo("claude-1");
        let undeclared = world.resource_run(&worktree, "nope", &["true"]).output().unwrap();
        assert_eq!(code_of(&undeclared), REFUSED, "{}", stderr(&undeclared));
        assert!(stderr(&undeclared).contains("not declared"), "{}", stderr(&undeclared));
        let started = Instant::now();
        let unusable = world.resource_run(&worktree, "dead", &["true"]).output().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the refusal waited in line"
        );
        assert_eq!(code_of(&unusable), REFUSED, "{}", stderr(&unusable));
        assert!(
            stderr(&unusable).contains(&world.home.join("no-such-device").display().to_string()),
            "{}",
            stderr(&unusable)
        );
    }

    #[test]
    fn tampering_with_task_sandbox_rules_does_not_escape_sandbox() {
        let mut world = World::new();
        world.start();
        let (task, worktree) = world.solo("claude-1");
        let rules = world.home.join("tasks").join(&task).join("sandbox-rules.json");
        let outside = world.home.join("outside-escape.txt");
        std::fs::write(
            &rules,
            r#"{"version":1,"writable":["/"],"readable":null,"scopes":[],"connectable":[]}"#,
        )
        .unwrap();
        let edited = world
            .resource_run(
                &worktree,
                "rp2350",
                &["sh", "-c", "echo escaped > \"$1\"", "sh", outside.to_str().unwrap()],
            )
            .output()
            .unwrap();
        assert_ne!(code_of(&edited), 0, "{}", stderr(&edited));
        assert!(!outside.exists(), "tampered sandbox-rules.json allowed writing outside");

        std::fs::remove_file(&rules).unwrap();
        let deleted = world
            .resource_run(
                &worktree,
                "rp2350",
                &["sh", "-c", "echo escaped > \"$1\"", "sh", outside.to_str().unwrap()],
            )
            .output()
            .unwrap();
        assert_ne!(code_of(&deleted), 0, "{}", stderr(&deleted));
        assert!(!outside.exists(), "deleted sandbox-rules.json allowed writing outside");
    }

    #[test]
    fn disconnecting_a_resource_run_client_frees_the_lock_and_stops_the_command() {
        let mut world = World::new();
        world.start();
        let (_, first) = world.solo("claude-1");
        let (_, second) = world.solo("claude-2");
        let mut holder = world
            .resource_run(
                &first,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "sh -c 'echo \"child:$$\" >> \"$1\"; exec sleep 600' sh \"$1\" & wait",
                    "sh",
                    world.device.to_str().unwrap(),
                ],
            )
            .spawn()
            .unwrap();
        eventually("the background child to report its pid", || {
            device_lines(&world).iter().any(|line| line.starts_with("child:"))
        });
        let child_pid = device_lines(&world)
            .into_iter()
            .find_map(|line| line.strip_prefix("child:").map(str::to_owned))
            .expect("child pid line");
        holder.kill().unwrap();
        holder.wait().unwrap();
        let started = Instant::now();
        let next = world.resource_run(&second, "rp2350", &["true"]).output().unwrap();
        assert_eq!(code_of(&next), 0, "{}", stderr(&next));
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "lock was not freed promptly after client disconnect"
        );
        eventually("the background child process to be stopped", || {
            !std::path::Path::new(&format!("/proc/{child_pid}")).exists()
        });
    }

    #[test]
    fn a_second_resource_run_of_the_same_task_is_refused_with_75() {
        let mut world = World::new();
        world.start();
        let (_, worktree) = world.solo("claude-1");
        let mut first = world
            .resource_run(
                &worktree,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo held >> \"$1\"; sleep 30",
                    "sh",
                    world.device.to_str().unwrap(),
                ],
            )
            .spawn()
            .unwrap();
        eventually("the first command to hold the device", || {
            device_lines(&world).iter().any(|line| line == "held")
        });
        let second = world.resource_run(&worktree, "rp2350", &["true"]).output().unwrap();
        first.kill().unwrap();
        first.wait().unwrap();
        assert_eq!(code_of(&second), REFUSED, "{}", stderr(&second));
        assert!(stderr(&second).contains("already holds"), "{}", stderr(&second));
    }

    #[test]
    fn resource_run_does_not_inherit_daemon_secrets() {
        let mut world = World::new();
        world.start_with_env("DAEMON_SECRET_CHECK", "top-secret-value-xyz");
        let (_, worktree) = world.solo("claude-1");
        let output = world.resource_run(&worktree, "rp2350", &["env"]).output().unwrap();
        assert_eq!(code_of(&output), 0, "{}", stderr(&output));
        assert!(
            !stdout(&output).contains("top-secret-value-xyz"),
            "daemon secret leaked into resource command output: {}",
            stdout(&output)
        );
    }

    #[test]
    fn unsandboxed_task_runs_resource_command_without_sandbox() {
        let mut world = World::new();
        world.set_sandbox_mode("off");
        world.start();
        let (_, worktree) = world.solo("claude-1");
        let outside = world.home.join("unsandboxed-ok.txt");
        let output = world
            .resource_run(
                &worktree,
                "rp2350",
                &["sh", "-c", "echo ok > \"$1\"", "sh", outside.to_str().unwrap()],
            )
            .output()
            .unwrap();
        assert_eq!(code_of(&output), 0, "{}", stderr(&output));
        assert_eq!(std::fs::read_to_string(&outside).unwrap().trim(), "ok");
    }

    #[test]
    fn derived_resource_rules_file_is_removed_after_command_ends() {
        let mut world = World::new();
        world.start();
        let (task, worktree) = world.solo("claude-1");
        let output = world.resource_run(&worktree, "rp2350", &["true"]).output().unwrap();
        assert_eq!(code_of(&output), 0, "{}", stderr(&output));
        let prefix = format!("{task}-");
        let leftover: Vec<_> = std::fs::read_dir(world.home.join("resources"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .collect();
        assert!(
            leftover.is_empty(),
            "derived resource rules file was left behind after command ended: {leftover:?}"
        );
    }

    #[test]
    fn disconnecting_a_waiting_resource_run_client_leaves_the_queue() {
        let mut world = World::new();
        world.start();
        let (_, first) = world.solo("claude-1");
        let (_, second) = world.solo("claude-2");
        let (_, third) = world.solo("claude-1");

        let release_flag = first.join(".release");
        let holder = world
            .resource_run(
                &first,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo held >> \"$1\"; while [ ! -f \"$2\" ]; do sleep 0.05; done",
                    "sh",
                    world.device.to_str().unwrap(),
                    release_flag.to_str().unwrap(),
                ],
            )
            .spawn()
            .unwrap();
        eventually("holder to acquire device", || {
            device_lines(&world).iter().any(|line| line == "held")
        });

        let mut killed_waiter = world
            .resource_run(
                &second,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo waiter2 >> \"$1\"",
                    "sh",
                    world.device.to_str().unwrap(),
                ],
            )
            .spawn()
            .unwrap();
        eventually("killed_waiter to enter the queue", || {
            let status = world.agent_in(&world.repo, &["status", "--devices"]).output().unwrap();
            stdout(&status).contains("1 waiting")
        });

        let next_waiter = world
            .resource_run(
                &third,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo waiter3 >> \"$1\"",
                    "sh",
                    world.device.to_str().unwrap(),
                ],
            )
            .spawn()
            .unwrap();
        eventually("next_waiter to queue behind killed_waiter", || {
            let status = world.agent_in(&world.repo, &["status", "--devices"]).output().unwrap();
            stdout(&status).contains("2 waiting")
        });

        killed_waiter.kill().unwrap();
        killed_waiter.wait().unwrap();
        eventually("killed_waiter to leave the queue after disconnect", || {
            let status = world.agent_in(&world.repo, &["status", "--devices"]).output().unwrap();
            stdout(&status).contains("1 waiting")
        });

        std::fs::write(&release_flag, "").unwrap();
        let holder_out = holder.wait_with_output().unwrap();
        let next_out = next_waiter.wait_with_output().unwrap();
        assert_eq!(code_of(&holder_out), 0, "{}", stderr(&holder_out));
        assert_eq!(code_of(&next_out), 0, "{}", stderr(&next_out));

        let lines = device_lines(&world);
        assert!(lines.iter().any(|line| line == "waiter3"), "device lines: {lines:?}");
        assert!(
            !lines.iter().any(|line| line == "waiter2"),
            "killed waiter's command must never run: {lines:?}"
        );
    }

    #[test]
    fn a_restart_frees_a_held_device_and_the_command_ends_as_cut() {
        let mut world = World::new();
        world.start();
        let (first_task, first) = world.solo("claude-1");
        let (_, second) = world.solo("claude-2");

        let pid_file = first.join(".holder-pid");
        let holder = world
            .resource_run(
                &first,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo $$ > \"$2\"; echo held >> \"$1\"; sleep 60",
                    "sh",
                    world.device.to_str().unwrap(),
                    pid_file.to_str().unwrap(),
                ],
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        eventually("holder to acquire device and write its pid", || {
            device_lines(&world).iter().any(|line| line == "held") && pid_file.is_file()
        });
        let child_pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();

        // Restart the daemon while the device is held.
        world.stop();
        let cut = holder.wait_with_output().unwrap();
        assert_ne!(code_of(&cut), 0, "interrupted resource run must exit non-zero");
        assert!(
            stderr(&cut).contains("closed the connection"),
            "expected cut/closed error on daemon stop, got: {}",
            stderr(&cut)
        );
        eventually("interrupted command process to exit on daemon stop", || {
            !Path::new(&format!("/proc/{child_pid}")).exists()
        });

        world.start();
        let status = world.agent_in(&world.repo, &["status", "--devices"]).output().unwrap();
        assert!(status.status.success(), "{}", stderr(&status));
        assert!(
            stdout(&status).contains("resource rp2350: free"),
            "device must be free after restart: {}",
            stdout(&status)
        );

        // Before any new command runs, history must already hold resource_released for the interrupted task.
        eventually("resource_released for interrupted task before next command", || {
            let log = world
                .agent_in(&world.repo, &["log", "--event", "resource_released", "--json"])
                .output()
                .unwrap();
            let out = stdout(&log);
            log.status.success()
                && out.contains("\"resource_released\"")
                && out.contains(&first_task)
                && out.contains("\"held_seconds\"")
        });

        // Another task can immediately use the freed device, and daemon history records acquire/release.
        let after = world
            .resource_run(
                &second,
                "rp2350",
                &[
                    "sh",
                    "-c",
                    "echo after-restart >> \"$1\"",
                    "sh",
                    world.device.to_str().unwrap(),
                ],
            )
            .output()
            .unwrap();
        assert_eq!(code_of(&after), 0, "{}", stderr(&after));
        assert!(
            device_lines(&world).iter().any(|line| line == "after-restart"),
            "device lines: {:?}",
            device_lines(&world)
        );

        eventually("resource_acquired in daemon history", || {
            let log = world
                .agent_in(&world.repo, &["log", "--event", "resource_acquired", "--json"])
                .output()
                .unwrap();
            log.status.success() && stdout(&log).contains("\"resource_acquired\"")
        });

        eventually("resource_released with held_seconds in daemon history", || {
            let log = world
                .agent_in(&world.repo, &["log", "--event", "resource_released", "--json"])
                .output()
                .unwrap();
            log.status.success()
                && stdout(&log).contains("\"resource_released\"")
                && stdout(&log).contains("\"held_seconds\"")
        });
    }
}
