//! The `agent` binary as a daemon with control authentication: the owner's token file, its rotation at a restart, and
//! the refusal of what a run may not ask.

#[cfg(test)]
#[path = "support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
mod control_daemon_process {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use agent_core::config::AbsolutePath;
    use agent_core::protocol::NotifyRequest;
    use agent_core::protocol::{
        Client, Command as ProtocolCommand, ControlToken, FailureKind, Frame, Outcome, Request, RequestId, Response,
        StatusRequest, WorkerRequestsRequest,
    };
    use agent_core::protocol::{HistoryQuery, HistoryRequest, Reply};
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// How many rounds the coalescing test spends asking the run's task again if a round's second ask was missed
    /// before the parking dumps of the round were released: each probe of a round is a legal pass either way, and a
    /// correct implementation coalesces a queued ask during all of them.
    const COALESCING_PROBE_ROUNDS: usize = 5;

    /// A daemon process that is killed and waited for when the guard is dropped.
    struct Daemon(Option<Child>);

    impl Drop for Daemon {
        fn drop(&mut self) {
            if let Some(child) = self.0.as_mut() {
                // The process may have ended already; the test checks what matters, the file and the socket.
                let _ignored_when_already_gone = child.kill();
                let _ignored_when_already_waited = child.wait();
            }
        }
    }

    fn agent() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    /// A home with a configuration whose `claude` is the stand-in, and no state.
    fn home() -> (tempfile::TempDir, Home) {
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
        (dir, home)
    }

    fn start_daemon(home: &Home) -> Daemon {
        Daemon(Some(
            agent()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", home.root())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ))
    }

    /// Calls `check` until it returns true, for at most [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stops the daemon with SIGTERM and waits for it to end.
    fn stop(mut daemon: Daemon) -> Output {
        let child = daemon.0.take().unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        child.wait_with_output().unwrap()
    }

    /// The owner's token as the file holds it.
    fn owner_token(home: &Home) -> String {
        std::fs::read_to_string(home.root().join("control.token")).unwrap()
    }

    /// Writes a configuration with the required control token, the full sandbox and the named supervisors.
    fn write_supervisor_config(home: &Home, base: &str, names: &[&str]) {
        let mut config = format!("{base}[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n");
        for name in names {
            config.push_str("[supervisors.");
            config.push_str(name);
            config.push_str("]\ncli = \"claude\"\n");
        }
        std::fs::write(home.config_file(), config).unwrap();
    }

    /// A home with a configuration and the named supervisors.
    fn supervisor_home(names: &[&str]) -> (tempfile::TempDir, Home) {
        let (dir, home) = home();
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        write_supervisor_config(&home, &base, names);
        (dir, home)
    }

    /// A supervisor home with a name short enough for the 107-byte Unix socket path of a full-sandbox run.
    fn short_supervisor_home(names: &[&str]) -> (tempfile::TempDir, Home) {
        let base_len = std::env::temp_dir().as_os_str().len();
        let available = 64usize.saturating_sub(base_len + 1);
        assert!(
            available >= 2,
            "the temporary directory path is too long for a full-sandbox run"
        );
        let random = available.clamp(2, 7) - 1;
        let dir = tempfile::Builder::new()
            .prefix("h")
            .rand_bytes(random)
            .tempdir()
            .unwrap();
        let short = Home::new(&abs(dir.path()));
        let (_template_dir, template) = home();
        let base = std::fs::read_to_string(template.config_file()).unwrap();
        let base = base.replacen(
            "[agents.claude-1]\ncli = \"claude\"\n",
            "[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\n",
            1,
        );
        let config_dir = short.root().join("claude-config");
        let base = format!(
            "{base}[accounts.claude]\nowner = \"claude\"\n[accounts.claude.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n",
            config_dir.display()
        );
        write_supervisor_config(&short, &base, names);
        (dir, short)
    }

    /// The supervisors' socket of `home`.
    fn supervisor_socket(home: &Home) -> PathBuf {
        home.root().join("supervisor-socket").join("supervisor.sock")
    }

    /// The token file of the supervisor `name`.
    fn supervisor_token_file(home: &Home, name: &str) -> PathBuf {
        home.root().join("supervisors").join(name).join("token")
    }

    /// The token currently written for the supervisor `name`.
    fn supervisor_token(home: &Home, name: &str) -> String {
        std::fs::read_to_string(supervisor_token_file(home, name)).unwrap()
    }

    /// `status` for the whole home, asking as `client` with the optional `token`.
    fn status_request(id: u64, client: Client, token: Option<&str>) -> Request {
        let mut request = Request::new(
            RequestId(id),
            client,
            ProtocolCommand::Status(StatusRequest { target: None }),
        );
        request.token = token.map(|token| ControlToken::new(token.to_owned()));
        request
    }

    /// Sends one request on `socket` and returns the daemon's answer.
    fn send_request(socket: &Path, request: &Request) -> Response {
        let mut stream = std::os::unix::net::UnixStream::connect(socket)
            .unwrap_or_else(|error| panic!("cannot connect to {}: {error}", socket.display()));
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream.write_all(request.to_line().unwrap().as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        match Frame::from_line(&line).unwrap() {
            Frame::Response(response) => response,
            Frame::Event(event) => panic!("unexpected event: {event:?}"),
        }
    }

    /// Asserts that `response` is a refusal and returns its message.
    fn refusal_message(response: &Response) -> String {
        match &response.result {
            Outcome::Error { error } => {
                assert_eq!(error.kind, FailureKind::Refused, "{error:?}");
                error.message.clone()
            }
            Outcome::Ok { reply } => panic!("the request was served: {reply:?}"),
        }
    }

    #[test]
    fn owner_token_file_is_private_at_start_and_removed_at_shutdown_and_renewed_at_restart() {
        let (_dir, home) = home();
        let token_file = home.root().join("control.token");

        let first = start_daemon(&home);
        eventually("the socket", || home.socket_file().exists());
        assert!(token_file.exists(), "the daemon writes the owner's token at start");
        let mode = std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let token = owner_token(&home);
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let ended = stop(first);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(!token_file.exists(), "a clean shutdown removes the owner's token");

        let second = start_daemon(&home);
        eventually("the socket of the second daemon", || home.socket_file().exists());
        let renewed = owner_token(&home);
        drop(stop(second));
        assert_ne!(renewed, token, "a restart writes a new owner's token");
    }

    const TEAM: &str = "team-20261111-153000-t5m8";
    const TASK: &str = "task-20261111-153001-k3x9";
    const OTHER_TASK: &str = "task-20261111-153002-m4n5";
    const LIST: &str = "Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n";

    /// A state with one solo team, and its worktree running the commands in `commands`, one agent command a line.
    fn seed_run(home: &Home, commands: &str) -> std::path::PathBuf {
        use std::str::FromStr as _;

        use agent_core::config::RepoName;
        use agent_core::ids::{TaskId, TeamId};
        use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};

        let task = TaskId::from_str(TASK).unwrap();
        let repo = RepoName::from_str("team-agents").unwrap();
        let member = Member::new(task.clone(), Participant::Normal("claude-1".parse().unwrap()));
        let team = Team::new(
            TeamId::from_str(TEAM).unwrap(),
            repo.clone(),
            Timestamp::from_str("2026-11-11T19:15:00Z").unwrap(),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            Crew::solo(member).unwrap(),
        );
        let mut state = State::new();
        state.insert_team(team).unwrap();
        std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
        let worktree = home.worktree_dir(&repo, &task);
        crate::recorded_worktree::create_on_branch(
            home,
            &worktree,
            crate::recorded_worktree::FIXTURE_WORK_BRANCH,
            None,
            "fixture\n",
        );
        std::fs::write(worktree.join(".fake-scenario"), "agent-script").unwrap();
        std::fs::write(worktree.join(".fake-agent-commands"), commands).unwrap();
        worktree.join(".fake-agent-results")
    }

    /// The lines the run's commands left in `results`: the exit status, the command and its output.
    fn results(results: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(results)
            .unwrap_or_default()
            .lines()
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()
    }

    #[test]
    fn a_run_is_refused_every_request_but_the_gate_of_its_own_task() {
        let (_dir, home) = home();
        // `stop` goes last: a stop that is served waits for the run, which waits for this command.
        let commands = format!("say {TEAM} hello\ngate {OTHER_TASK}\ngate\nstop {TEAM}\n");
        let results_file = seed_run(&home, &commands);
        let daemon = start_daemon(&home);

        eventually("the answers to the first three commands", || {
            results(&results_file).len() >= 3
        });
        let refused_line = format!("a run may ask the daemon only for the gate of its own task ({TASK})");
        let answers = results(&results_file);
        assert_ne!(answers[0][0], "0", "say must be refused: {:?}", answers[0]);
        assert!(answers[0][2].contains(&refused_line), "{:?}", answers[0]);
        assert_ne!(
            answers[1][0], "0",
            "another task's gate must be refused: {:?}",
            answers[1]
        );
        assert!(answers[1][2].contains(&refused_line), "{:?}", answers[1]);
        assert!(
            !answers[2][2].contains(&refused_line),
            "the own gate is served: {:?}",
            answers[2]
        );

        eventually("the answer to stop", || results(&results_file).len() == 4);
        let answers = results(&results_file);
        drop(stop(daemon));
        assert_ne!(answers[3][0], "0", "stop must be refused: {:?}", answers[3]);
        assert!(answers[3][2].contains(&refused_line), "{:?}", answers[3]);
    }

    /// Writes `[control] require_token` into the home's configuration.
    fn set_require_token(home: &Home, value: bool) {
        let mut config = std::fs::read_to_string(home.config_file()).unwrap();
        config = format!("{config}[control]\nrequire_token = {value}\n");
        std::fs::write(home.config_file(), config).unwrap();
    }

    /// `agent status --json` run as the owner: no run's variables, so the command sends the owner's token it reads.
    fn owner_status(home: &Home) -> Output {
        agent()
            .arg("status")
            .arg("--json")
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .unwrap()
    }

    #[test]
    fn owner_request_with_require_token_true_needs_the_owner_token_file() {
        let (_dir, home) = home();
        set_require_token(&home, true);
        let token_file = home.root().join("control.token");
        let daemon = start_daemon(&home);
        eventually("the socket", || home.socket_file().exists());

        let with_token = owner_status(&home);
        assert!(
            with_token.status.success(),
            "{}",
            String::from_utf8_lossy(&with_token.stderr)
        );

        std::fs::write(&token_file, "0".repeat(64)).unwrap();
        let wrong = owner_status(&home);
        assert!(!wrong.status.success(), "a wrong owner's token is refused");
        assert!(String::from_utf8_lossy(&wrong.stderr).contains("no valid owner's token"));

        std::fs::remove_file(&token_file).unwrap();
        let missing = owner_status(&home);
        assert!(
            !missing.status.success(),
            "a request without the owner's token is refused"
        );
        assert!(String::from_utf8_lossy(&missing.stderr).contains("no valid owner's token"));

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let log = String::from_utf8_lossy(&ended.stderr);
        assert!(
            log.contains("control_refused"),
            "a refused owner request is logged: {log}"
        );
    }

    #[test]
    fn owner_request_with_require_token_false_is_served_without_a_token_but_not_with_a_wrong_or_old_one() {
        let (_dir, home) = home();
        let token_file = home.root().join("control.token");
        let first = start_daemon(&home);
        eventually("the socket", || home.socket_file().exists());
        let old_token = owner_token(&home);
        drop(stop(first));

        let second = start_daemon(&home);
        eventually("the socket of the second daemon", || home.socket_file().exists());
        std::fs::remove_file(&token_file).unwrap();
        let without = owner_status(&home);
        assert!(without.status.success(), "{}", String::from_utf8_lossy(&without.stderr));

        std::fs::write(&token_file, &old_token).unwrap();
        let old = owner_status(&home);
        assert!(!old.status.success(), "a token of an earlier start is refused");
        assert!(String::from_utf8_lossy(&old.stderr).contains("no valid owner's token"));
        drop(stop(second));
    }

    #[test]
    fn each_refused_run_request_is_logged_as_control_refused_and_changes_nothing() {
        let (_dir, home) = home();
        let commands = format!("say {TEAM} hello\ngate {OTHER_TASK}\ngate\nstop {TEAM}\n");
        let results_file = seed_run(&home, &commands);
        let daemon = start_daemon(&home);
        eventually("the answer to stop", || results(&results_file).len() == 4);
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let log = String::from_utf8_lossy(&ended.stderr).into_owned();
        let refused: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("event=control_refused"))
            .collect();
        assert_eq!(refused.len(), 3, "say, another task's gate and stop are refused: {log}");
        for command in ["say", "gate", "stop"] {
            let quoted = format!("\"command\":\"{command}\"");
            assert!(
                refused.iter().any(|line| line.contains(&quoted)),
                "{command} is logged: {refused:?}"
            );
        }
        let run_task = format!("task={TASK} ");
        assert!(
            refused.iter().all(|line| line.contains(&run_task)),
            "each record names the run's task: {refused:?}"
        );
        assert!(!log.contains("hello"), "the refused say is not delivered: {log}");
        let state = std::fs::read_to_string(home.state_file()).unwrap();
        assert!(state.contains(TEAM), "the refused stop leaves the team in the state");
    }

    /// Every file under `dir`, read as bytes, with the sidecar files of the history database among them.
    fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(&current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    found.push((path, bytes));
                }
            }
        }
        found
    }

    #[test]
    fn a_run_token_is_in_no_history_row_and_no_debug_bundle() {
        let (dir, home) = home();
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        // The fake CLI writes the names and values of the variables it was given to `.fake-env-names`.
        std::fs::write(worktree.join(".fake-scenario"), "env-names AGENT_RUN_TOKEN").unwrap();
        let daemon = start_daemon(&home);
        eventually("the run's environment", || {
            match std::fs::read_to_string(worktree.join(".fake-env-names")) {
                Ok(names) => names
                    .split_inclusive('\n')
                    .any(|line| line.starts_with("AGENT_RUN_TOKEN=") && line.ends_with('\n')),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => panic!("cannot read the run's environment: {error}"),
            }
        });
        let names = std::fs::read_to_string(worktree.join(".fake-env-names")).unwrap();
        let token = names
            .lines()
            .find_map(|line| line.strip_prefix("AGENT_RUN_TOKEN="))
            .unwrap()
            .to_owned();
        assert_eq!(token.len(), 64, "the run got its own token: {names}");
        // `agent debug` reads the secrets file of the home; an empty one holds no secret.
        let secrets = home.root().join("secrets.toml");
        std::fs::write(&secrets, "").unwrap();
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
        let bundle = dir.path().join("bundle");
        let debug = agent()
            .arg("debug")
            .arg("--team")
            .arg(TEAM)
            .arg("--out")
            .arg(&bundle)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .unwrap();
        assert!(debug.status.success(), "{}", String::from_utf8_lossy(&debug.stderr));
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let needle = token.as_bytes();
        let contains = |haystack: &[u8]| haystack.windows(needle.len()).any(|window| window == needle);
        let history: Vec<Vec<u8>> = ["history.db", "history.db-wal"]
            .iter()
            .filter_map(|name| std::fs::read(home.root().join(name)).ok())
            .collect();
        assert!(!history.is_empty(), "the history database was written");
        assert!(
            history.iter().all(|bytes| !contains(bytes)),
            "the run token is in no history row"
        );
        let leaked: Vec<PathBuf> = files_under(&bundle)
            .into_iter()
            .filter(|(_, bytes)| contains(bytes))
            .map(|(path, _)| path)
            .collect();
        assert!(leaked.is_empty(), "no debug bundle holds the run token: {leaked:?}");
    }

    /// The run directory of the one run of the task that the daemon has started, once it has one.
    fn run_dir(home: &Home) -> Option<PathBuf> {
        use std::str::FromStr as _;

        use agent_core::ids::TaskId;
        let task = TaskId::from_str(TASK).unwrap();
        std::fs::read_dir(home.runs_dir(&task))
            .ok()?
            .next()
            .map(|entry| entry.unwrap().path())
    }

    /// The run token files of `home`: each file name and the token it holds.
    fn token_files(home: &Home) -> Vec<(String, String)> {
        let Ok(entries) = std::fs::read_dir(home.root().join("run-tokens")) else {
            return Vec::new();
        };
        entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "token"))
            .filter_map(|path| {
                let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                match std::fs::read_to_string(&path) {
                    Ok(token) => Some((name, token)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => panic!("cannot read run token {}: {error}", path.display()),
                }
            })
            .collect()
    }

    /// Waits until the run of the task holds `token` in its raw output, then returns the run directory.
    fn run_holding_token(home: &Home, token: &str) -> PathBuf {
        let mut found = None;
        eventually("the live run to print its token", || {
            found = run_dir(home)
                .filter(|dir| std::fs::read_to_string(dir.join("out.jsonl")).is_ok_and(|text| text.contains(token)));
            found.is_some()
        });
        found.unwrap()
    }

    /// A run that prints its own token and waits: the token file exists exactly while the run goes.
    #[test]
    fn a_run_token_file_lives_while_the_run_goes_and_is_gone_after_its_end() {
        let (_dir, home) = home();
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        let daemon = start_daemon(&home);
        eventually("the run token file", || !token_files(&home).is_empty());
        let files = token_files(&home);
        assert_eq!(files.len(), 1, "one live run, one token file: {files:?}");
        let (name, token) = files[0].clone();
        assert_eq!(token.len(), 64, "the file holds the bare token");
        let dir = home.root().join("run-tokens");
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(
            std::fs::metadata(dir.join(&name)).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let run = run_holding_token(&home, &token);
        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
        eventually("the run to end and its token file to go", || {
            token_files(&home).is_empty()
        });
        let out = std::fs::read_to_string(run.join("out.jsonl")).unwrap();
        assert!(!out.contains(&token), "the run output keeps no token: {out}");
        assert!(out.contains("[REDACTED]"), "the marker takes the token's place: {out}");
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// A daemon killed while its run goes leaves the run's token in its output; the next start scrubs it and removes
    /// the token file.
    #[test]
    fn a_daemon_killed_during_a_run_has_the_run_token_scrubbed_at_its_next_start() {
        let (_dir, home) = home();
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        let mut daemon = start_daemon(&home);
        eventually("the run token file", || !token_files(&home).is_empty());
        let (name, token) = token_files(&home).remove(0);
        let run = run_holding_token(&home, &token);
        let mut child = daemon.0.take().unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, Signal::KILL).unwrap();
        child.wait().unwrap();
        assert!(
            home.root().join("run-tokens").join(&name).exists(),
            "the killed daemon left its token file"
        );
        assert!(std::fs::read_to_string(run.join("out.jsonl")).unwrap().contains(&token));

        let restarted = start_daemon(&home);
        eventually("the next start to remove the killed run's token file", || {
            !home.root().join("run-tokens").join(&name).exists()
        });
        let out = std::fs::read_to_string(run.join("out.jsonl")).unwrap();
        assert!(!out.contains(&token), "the next start scrubs the token: {out}");
        assert!(out.contains("[REDACTED]"), "{out}");
        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
        let ended = stop(restarted);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// `agent debug` taken while a run goes holds neither the run's token in its copy of the run's files nor a token
    /// file.
    #[test]
    fn agent_debug_during_a_live_run_holds_no_run_token() {
        let (dir, home) = home();
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        let daemon = start_daemon(&home);
        eventually("the run token file", || !token_files(&home).is_empty());
        let (_name, token) = token_files(&home).remove(0);
        let _run = run_holding_token(&home, &token);
        let secrets = home.root().join("secrets.toml");
        std::fs::write(&secrets, "").unwrap();
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
        let bundle = dir.path().join("bundle");
        let debug = agent()
            .arg("debug")
            .arg("--team")
            .arg(TEAM)
            .arg("--out")
            .arg(&bundle)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .unwrap();
        assert!(debug.status.success(), "{}", String::from_utf8_lossy(&debug.stderr));
        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let copies = files_under(&bundle);
        assert!(
            copies
                .iter()
                .any(|(path, _)| path.file_name().is_some_and(|name| name == "out.jsonl")),
            "the bundle copies the live run's output, so the test means something: {copies:?}"
        );
        let needle = token.as_bytes();
        let leaked: Vec<PathBuf> = copies
            .iter()
            .filter(|(path, bytes)| {
                bytes.windows(needle.len()).any(|window| window == needle)
                    || path.to_string_lossy().contains("run-tokens")
            })
            .map(|(path, _)| path.clone())
            .collect();
        assert!(
            leaked.is_empty(),
            "no debug bundle holds the run token or its file: {leaked:?}"
        );
    }

    /// A run that prints its own token on stderr and then holds: once the run has ended, its `err.log` keeps no token.
    #[test]
    fn a_run_token_printed_on_stderr_is_removed_from_err_log_at_its_end() {
        let (_dir, home) = home();
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold-stderr").unwrap();
        let daemon = start_daemon(&home);
        eventually("the run token file", || !token_files(&home).is_empty());
        let (_, token) = token_files(&home).remove(0);
        let run = run_dir(&home).unwrap();
        eventually("the run to print its token on stderr", || {
            std::fs::read_to_string(run.join("err.log")).is_ok_and(|text| text.contains(&token))
        });
        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
        eventually("the run to end and its token file to go", || {
            token_files(&home).is_empty()
        });

        let err = std::fs::read_to_string(run.join("err.log")).unwrap();
        assert!(!err.contains(&token), "the run's err.log keeps no token: {err}");
        assert!(err.contains("[REDACTED]"), "the marker takes the token's place: {err}");
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// The summary of `agent debug` states whether `[control] require_token` is on and how many run tokens are live,
    /// and never a token's value.
    #[test]
    fn agent_debug_summary_states_the_control_requirement_and_the_live_run_tokens() {
        let (dir, home) = home();
        set_require_token(&home, true);
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        let daemon = start_daemon(&home);
        eventually("the run token file", || !token_files(&home).is_empty());
        let (_name, token) = token_files(&home).remove(0);
        let _run = run_holding_token(&home, &token);
        let secrets = home.root().join("secrets.toml");
        std::fs::write(&secrets, "").unwrap();
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
        let bundle = dir.path().join("bundle");
        let debug = agent()
            .arg("debug")
            .arg("--team")
            .arg(TEAM)
            .arg("--out")
            .arg(&bundle)
            .env("AGENTS_HOME", home.root())
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .unwrap();
        assert!(debug.status.success(), "{}", String::from_utf8_lossy(&debug.stderr));
        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let summary = files_under(&bundle)
            .into_iter()
            .find(|(path, _)| path.file_name().is_some_and(|name| name == "SUMMARY.md"))
            .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
            .expect("the bundle has a summary");
        assert!(
            summary.contains("`[control] require_token` is true; live run tokens: 1"),
            "the summary states the control line: {summary}"
        );
        assert!(!summary.contains(&token), "the summary holds no run token");
    }

    #[test]
    fn a_supervisor_token_is_a_supervisor_on_its_socket() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let token = supervisor_token(&home, "alpha");
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let root = home.root().join("supervisors");
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(
            std::fs::metadata(root.join("alpha")).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(supervisor_token_file(&home, "alpha"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);

        let response = send_request(&socket, &status_request(1, Client::Cli, Some(&token)));
        assert!(
            matches!(response.result, Outcome::Ok { .. }),
            "a supervisor token is served on its socket: {response:?}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(!socket.exists(), "a clean shutdown removes the supervisor socket");
    }

    #[test]
    fn the_supervisor_socket_refuses_the_owner_and_runs_and_no_token() {
        let (_dir, home) = short_supervisor_home(&["alpha"]);
        let results_file = seed_run(&home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        eventually("the run token file", || !token_files(&home).is_empty());
        let owner = owner_token(&home);
        let (_, run_token) = token_files(&home).remove(0);
        let task = TASK.parse().unwrap();

        let requests = [
            status_request(1, Client::Cli, None),
            status_request(2, Client::Cli, Some(&owner)),
            status_request(3, Client::Run { task }, Some(&run_token)),
        ];
        for request in &requests {
            let response = send_request(&socket, request);
            let message = refusal_message(&response);
            assert!(
                message.contains("supervisor.sock accepts only a configured supervisor's token"),
                "unexpected refusal: {message}"
            );
        }
        let supervisor = supervisor_token(&home, "alpha");
        let served = send_request(&socket, &status_request(4, Client::Cli, Some(&supervisor)));
        assert!(
            matches!(served.result, Outcome::Ok { .. }),
            "a supervisor token is served on the supervisor socket: {served:?}"
        );

        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_token_is_refused_on_the_control_socket() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("both sockets", || home.socket_file().exists() && socket.exists());
        let supervisor = supervisor_token(&home, "alpha");

        let response = send_request(&home.socket_file(), &status_request(1, Client::Cli, Some(&supervisor)));
        let message = refusal_message(&response);
        assert!(message.contains("supervisor.sock"), "{message}");
        assert!(message.contains("control socket"), "{message}");

        let owner = owner_token(&home);
        let served = send_request(&home.socket_file(), &status_request(2, Client::Cli, Some(&owner)));
        assert!(
            matches!(served.result, Outcome::Ok { .. }),
            "the owner's own token stays valid on the control socket: {served:?}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_removed_supervisor_loses_its_token() {
        let (_dir, home) = home();
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        write_supervisor_config(&home, &base, &["alpha", "beta"]);
        let first = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let alpha_old = supervisor_token(&home, "alpha");
        let beta_old = supervisor_token(&home, "beta");
        let ended = stop(first);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        write_supervisor_config(&home, &base, &["alpha"]);
        let second = start_daemon(&home);
        eventually("the supervisor socket of the second daemon", || socket.exists());
        let alpha_new = supervisor_token(&home, "alpha");
        assert_ne!(alpha_new, alpha_old, "a restart renews a supervisor's token");
        assert!(
            !home.root().join("supervisors").join("beta").exists(),
            "a supervisor no longer configured loses its directory"
        );
        let response = send_request(&socket, &status_request(1, Client::Cli, Some(&beta_old)));
        let message = refusal_message(&response);
        assert!(
            message.contains("supervisor.sock accepts only a configured supervisor's token"),
            "the removed supervisor's old token is refused: {message}"
        );
        let ended = stop(second);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn supervisor_refusals_are_logged_as_request_refused_with_the_reason() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("both sockets", || home.socket_file().exists() && socket.exists());
        let supervisor = supervisor_token(&home, "alpha");

        let not_a_supervisor = refusal_message(&send_request(&socket, &status_request(1, Client::Cli, None)));
        let on_control = refusal_message(&send_request(
            &home.socket_file(),
            &status_request(2, Client::Cli, Some(&supervisor)),
        ));

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let log = String::from_utf8_lossy(&ended.stderr);
        let refused: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("event=request_refused"))
            .collect();
        assert_eq!(refused.len(), 2, "both supervisor refusals are logged: {log}");
        for line in &refused {
            assert!(line.contains("\"command\":\"status\""), "{line}");
            assert!(line.contains("\"reason\":"), "{line}");
        }
        let supervisor_side = format!("\"reason\":{not_a_supervisor:?}");
        let control_side = format!("\"reason\":{on_control:?}");
        assert!(
            refused
                .iter()
                .any(|line| line.contains("\"listener\":\"supervisor\"") && line.contains(&supervisor_side)),
            "the supervisor socket refusal names its listener and reason: {refused:?}"
        );
        assert!(
            refused.iter().any(|line| line.contains("\"listener\":\"control\"")
                && line.contains("\"name\":\"alpha\"")
                && line.contains(&control_side)),
            "the control refusal names the supervisor and reason: {refused:?}"
        );
        assert!(!log.contains(&supervisor), "the supervisor's token is never logged");
    }

    #[test]
    fn without_supervisors_no_second_socket_is_bound() {
        let (_dir, home) = home();
        let daemon = start_daemon(&home);
        eventually("the socket", || home.socket_file().exists());
        assert!(!home.root().join("supervisors").exists());
        assert!(!home.root().join("supervisor-socket").exists());
        assert!(!supervisor_socket(&home).exists());

        let status = owner_status(&home);
        assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let log = String::from_utf8_lossy(&ended.stderr);
        assert!(!log.contains("supervisor"), "no supervisor line in the log: {log}");
        assert!(
            !log.contains("request_refused"),
            "no new refusal line in the log: {log}"
        );
    }

    #[test]
    fn the_supervisor_socket_directory_is_private() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let directory = home.root().join("supervisor-socket");
        assert!(directory.is_dir());
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    // Rule: the supervisors' socket directory outlives a daemon restart, so a supervisor container that mounts it keeps
    // reaching the new socket; only the socket file is replaced (#1285).
    #[test]
    fn the_supervisor_socket_directory_survives_a_restart() {
        use std::os::unix::fs::MetadataExt as _;
        let (_dir, home) = supervisor_home(&["alpha"]);
        let directory = home.root().join("supervisor-socket");
        let socket = supervisor_socket(&home);
        let daemon = start_daemon(&home);
        eventually("the supervisor socket", || socket.exists());
        let before = std::fs::metadata(&directory).unwrap().ino();

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(directory.is_dir(), "the directory stays when the daemon ends");
        assert!(!socket.exists(), "the socket file goes when the daemon ends");
        assert_eq!(
            std::fs::metadata(&directory).unwrap().ino(),
            before,
            "the same directory, not a new one"
        );

        let daemon = start_daemon(&home);
        eventually("the supervisor socket again", || socket.exists());
        assert_eq!(
            std::fs::metadata(&directory).unwrap().ino(),
            before,
            "the restarted daemon binds in the same directory"
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    // Rule: a daemon started without supervisors still removes the directory a supervisor configuration left (#1285).
    #[test]
    fn a_start_without_supervisors_removes_the_left_socket_directory() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let directory = home.root().join("supervisor-socket");
        let daemon = start_daemon(&home);
        eventually("the supervisor socket", || supervisor_socket(&home).exists());
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));

        let config = std::fs::read_to_string(home.config_file()).unwrap();
        let without = config.split("[supervisors.").next().unwrap().to_owned();
        std::fs::write(home.config_file(), without).unwrap();
        let daemon = start_daemon(&home);
        eventually("the socket", || home.socket_file().exists());
        eventually("the supervisor directory removed", || !directory.exists());
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_looser_supervisor_socket_directory_is_tightened() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let directory = home.root().join("supervisor-socket");
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_socket_path_that_is_not_a_directory_stops_the_start() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let path = home.root().join("supervisor-socket");
        std::fs::write(&path, "not a directory").unwrap();
        let mut daemon = start_daemon(&home);
        let child = daemon.0.as_mut().unwrap();
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the daemon did not stop on a non-directory supervisor-socket path"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        daemon.0 = None;

        assert!(
            !status.success(),
            "the daemon started despite a non-directory supervisor-socket path"
        );
        assert!(path.is_file(), "the path was replaced instead of refused");
    }

    #[test]
    fn a_supervisor_without_permission_is_refused_a_gate_and_the_refusal_is_logged() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let supervisor = supervisor_token(&home, "alpha");
        let task: agent_core::ids::TaskId = "task-20261224-065303-oarq".parse().unwrap();
        let mut request = Request::new(
            RequestId(7),
            Client::Cli,
            ProtocolCommand::Gate(agent_core::protocol::GateRequest { task }),
        );
        request.token = Some(ControlToken::new(supervisor));

        let refused = refusal_message(&send_request(&socket, &request));

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(refused.contains("may not send `gate`"), "{refused}");
        let log = String::from_utf8_lossy(&ended.stderr);
        assert!(
            log.lines().any(|line| line.contains("event=request_refused")
                && line.contains("\"command\":\"gate\"")
                && line.contains("\"reason\":")),
            "the refusal is logged as request_refused with its reason: {log}"
        );
    }

    /// A home whose supervisor `alpha` holds the named permissions, with the team of [`TASK`] in its state, so that a
    /// control of that task has a task to act on.
    fn seeded_supervisor_home(permissions: &str) -> (tempfile::TempDir, Home) {
        use std::str::FromStr as _;

        use agent_core::config::RepoName;
        use agent_core::ids::{TaskId, TeamId};
        use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};

        let (dir, home) = home();
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        std::fs::write(
            home.config_file(),
            format!(
                "{base}[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\n\
                 permissions = [{permissions}]\n"
            ),
        )
        .unwrap();
        let task = TaskId::from_str(TASK).unwrap();
        let member = Member::new(task, Participant::Normal("claude-1".parse().unwrap()));
        let team = Team::new(
            TeamId::from_str(TEAM).unwrap(),
            RepoName::from_str("team-agents").unwrap(),
            Timestamp::from_str("2026-11-11T19:15:00Z").unwrap(),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            Crew::solo(member).unwrap(),
        );
        let mut state = State::new();
        state.insert_team(team).unwrap();
        std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
        (dir, home)
    }

    /// A control of [`TASK`], built by `control`, sent on the supervisor socket with the token of `alpha`.
    fn control_request_by_alpha(
        home: &Home,
        control: fn(agent_core::protocol::ControlRequest) -> ProtocolCommand,
    ) -> Request {
        let task = agent_core::ids::TaskId::from_str(TASK).unwrap();
        let mut request = Request::new(
            RequestId(8),
            Client::Cli,
            control(agent_core::protocol::ControlRequest {
                target: agent_core::protocol::Target::Task(task),
            }),
        );
        request.token = Some(ControlToken::new(supervisor_token(home, "alpha")));
        request
    }

    /// The bytes of the history database and, when it exists, its write-ahead log.
    /// The database must be readable; only a missing write-ahead log is not an error.
    fn history_bytes(home: &Home) -> std::io::Result<Vec<Vec<u8>>> {
        let mut files = vec![std::fs::read(home.root().join("history.db"))?];
        match std::fs::read(home.root().join("history.db-wal")) {
            Ok(bytes) => files.push(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        Ok(files)
    }

    #[test]
    fn a_configured_permission_permits_a_supervisor_control_and_its_history_names_the_supervisor() {
        let (_dir, home) = seeded_supervisor_home("\"resume\"");
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let request = control_request_by_alpha(&home, ProtocolCommand::Resume);

        let response = send_request(&socket, &request);

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(matches!(response.result, Outcome::Ok { .. }), "{response:?}");
        let needle = br#""decided_by":{"kind":"supervisor","name":"alpha"}"#;
        let history = history_bytes(&home).expect("the history database is readable");
        assert!(
            history
                .iter()
                .any(|bytes| bytes.windows(needle.len()).any(|window| window == needle)),
            "the control is recorded with its supervisor"
        );
    }

    #[test]
    fn a_supervisor_without_the_permission_of_a_control_is_refused_and_the_refusal_names_it() {
        let (_dir, home) = seeded_supervisor_home("\"say\"");
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let request = control_request_by_alpha(&home, ProtocolCommand::Pause);

        let refused = refusal_message(&send_request(&socket, &request));

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(refused.contains("may not send `pause`"), "{refused}");
        assert!(refused.contains("the `pause` permission"), "{refused}");
        let log = String::from_utf8_lossy(&ended.stderr);
        assert!(
            log.lines()
                .any(|line| line.contains("event=request_refused") && line.contains("\"command\":\"pause\"")),
            "the refusal is logged as request_refused: {log}"
        );
        let needle = br#""decided_by":{"kind":"supervisor""#;
        let history = history_bytes(&home).expect("the history database is readable");
        assert!(
            history
                .iter()
                .all(|bytes| !bytes.windows(needle.len()).any(|window| window == needle)),
            "a refused control is recorded nowhere"
        );
    }

    /// Writes the home's configuration with `bus` as the agentbus of the binaries.
    fn agentbus_config(home: &Home, bus: &Path) {
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\
                 [binaries]\nclaude = \"{fake}\"\nagentbus = \"{}\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                bus.display()
            ),
        )
        .unwrap();
    }

    /// An executable `agentbus` that prints `output` for every subcommand.
    fn bus_that_says(home: &Home, output: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let bus = home.root().join("fixture-bus");
        std::fs::write(&bus, format!("#!/bin/sh\ncat <<'BUS'\n{output}\nBUS\n")).unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        bus
    }

    /// An executable `agentbus` like [`Self::bus_that_says`] whose every `helper-dump` logs one line to the log at
    /// `dumps` (the number of its start in the sequence of dumps), waits until the release file of that number
    /// exists under `release`, and only then answers. A dump that has started but no release yet is holding, so a
    /// test reads from `dumps` how many dumps parked and frees from `release` exactly the ones it released.
    fn bus_that_dumps_parked_and_released_one_by_one(
        home: &Home,
        output: &str,
        release: &Path,
        dumps: &Path,
    ) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let bus = home.root().join("fixture-bus");
        std::fs::write(
            &bus,
            format!(
                "#!/bin/sh\
                 \nif [ \"$1\" = helper-dump ]; then\
                 \n  n=$(( $(wc -l < \"{}\" 2>/dev/null) + 1 ))\
                 \n  echo dumped >> \"{}\"\
                 \n  until [ -f \"{}-$n\" ]; do sleep 0.05; done\
                 \nfi\
                 \ncat <<'BUS'\
                 \n{}\
                 \nBUS\n",
                dumps.display(),
                dumps.display(),
                release.display(),
                output
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        bus
    }

    /// How many times the `helper-dump` fixture has run.
    fn dump_count(log: &Path) -> usize {
        std::fs::read_to_string(log).unwrap_or_default().lines().count()
    }

    /// Ends a background release thread of the coalescing probe even when a step around it unwinds, so the thread
    /// does not keep polling releases whose files have gone with the test's home.
    struct StopReleaseThread {
        /// The flag the release thread polls to end.
        gone: Arc<std::sync::atomic::AtomicBool>,
        /// The handle of the release thread, set once it has started.
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for StopReleaseThread {
        /// Ends the release thread: the flag first, so the loop leaves on its next check, then its join.
        fn drop(&mut self) {
            self.gone.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                thread.join().expect("the release thread ends");
            }
        }
    }

    /// A daemon whose solo task holds a live run, configured with `bus`; returns it with the run's token.
    fn a_running_task_with_bus(home: &Home, bus: &Path) -> (Daemon, String) {
        agentbus_config(home, bus);
        let results_file = seed_run(home, "");
        let worktree = results_file.parent().unwrap().to_path_buf();
        std::fs::write(worktree.join(".fake-scenario"), "token-hold").unwrap();
        let daemon = start_daemon(home);
        eventually("the run token file", || !token_files(home).is_empty());
        let (_, token) = token_files(home).remove(0);
        (daemon, token)
    }

    /// A `worker_requests` line on the control socket: a run of the task has the run token at hand.
    fn worker_requests_request(id: u64, task_name: &str, token: Option<&str>) -> Request {
        let mut request = Request::new(
            RequestId(id),
            Client::Run {
                task: task_name.parse().unwrap(),
            },
            ProtocolCommand::WorkerRequests(WorkerRequestsRequest {
                task: task_name.parse().unwrap(),
            }),
        );
        request.token = token.map(|token| ControlToken::new(token.to_owned()));
        request
    }

    #[test]
    fn the_daemon_answers_the_worker_requests_of_the_runs_own_task() {
        let (_dir, home) = home();
        let bus = bus_that_says(&home, r#"[{"id":42,"step":"1.1","status":"running"}]"#);
        let (daemon, token) = a_running_task_with_bus(&home, &bus);

        let response = send_request(&home.socket_file(), &worker_requests_request(1, TASK, Some(&token)));

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let requests = match response.result {
            Outcome::Ok { reply } => match reply {
                agent_core::protocol::Reply::WorkerRequests { requests } => requests,
                other => panic!("the daemon answered with {other:?}"),
            },
            Outcome::Error { error } => panic!("the daemon refused: {error:?}"),
        };
        let expected = agent_core::decide::worker_steps::TaskRequest {
            id: agent_core::decide::worker_steps::RequestId(std::num::NonZeroU64::new(42).expect("42 is not zero")),
            step: Some("1.1".parse().expect("a valid item id")),
            status: agent_core::decide::worker_steps::RequestStatus::Running,
        };
        assert_eq!(
            requests,
            vec![expected],
            "the run reads its own task's requests through the daemon"
        );
    }

    #[test]
    fn a_run_token_cannot_ask_for_another_tasks_worker_requests() {
        let (_dir, home) = home();
        let bus = bus_that_says(&home, r#"[{"id":42,"step":"1.1","status":"running"}]"#);
        let (daemon, token) = a_running_task_with_bus(&home, &bus);

        let response = send_request(
            &home.socket_file(),
            &worker_requests_request(1, OTHER_TASK, Some(&token)),
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let error = match response.result {
            Outcome::Error { error } => error,
            Outcome::Ok { reply } => panic!("the daemon answered the other task's request: {reply:?}"),
        };
        assert_eq!(error.kind, FailureKind::Refused, "{error:?}");
        assert!(
            error.message.contains(TASK),
            "the refusal names the credential's task: {error:?}"
        );
        assert!(
            error.message.contains(OTHER_TASK),
            "the refusal names the asked task: {error:?}"
        );
        assert!(
            error.message.contains("a run may ask the daemon only"),
            "the refusal tells the policy: {error:?}"
        );
    }

    /// Reads the facts of the run-run reply the fixture daemon answers with.
    fn worker_requests_of(response: &Response) -> Vec<agent_core::decide::worker_steps::TaskRequest> {
        match &response.result {
            Outcome::Ok { reply } => match reply {
                agent_core::protocol::Reply::WorkerRequests { requests } => requests.clone(),
                other => panic!("the daemon answered with {other:?}"),
            },
            Outcome::Error { error } => panic!("the daemon refused: {error:?}"),
        }
    }

    #[test]
    fn an_owner_serves_a_status_while_a_worker_requests_lookup_goes_and_coalesces_them() {
        let (_dir, home) = home();
        let release = home.root().join("release-the-dump");
        let log = home.root().join("fixture-dumps.log");
        let bus = bus_that_dumps_parked_and_released_one_by_one(
            &home,
            r#"[{"id":42,"step":"1.1","status":"running"}]"#,
            &release,
            &log,
        );
        let (daemon, token) = a_running_task_with_bus(&home, &bus);
        let socket = home.socket_file();
        let expect = vec![agent_core::decide::worker_steps::TaskRequest {
            id: agent_core::decide::worker_steps::RequestId(std::num::NonZeroU64::new(42).expect("42 is not zero")),
            step: Some("1.1".parse().expect("a valid item id")),
            status: agent_core::decide::worker_steps::RequestStatus::Running,
        }];

        // The probe: one round asks for the run's task twice, and a round is correct either way. The first ask of
        // the round parks its dump at the fake bus (no release file exists yet), the second asks the same task, then
        // the round releases every park and the askers are served. When the second ask reached the daemon while the
        // dump was parked, it coalesced onto that dump and the round ran one dump for two asks; when it reached the
        // daemon only after the releases, one dump per ask is right. Once a round observed the two asks served by
        // one dump, the coalescing is proven by the state of the round and no clock is consulted.
        let mut coalesced = None;
        for round in 1..=COALESCING_PROBE_ROUNDS {
            let parked = dump_count(&log);
            let first = std::thread::spawn({
                let socket = socket.clone();
                let token = token.clone();
                move || send_request(&socket, &worker_requests_request(1, TASK, Some(&token)))
            });
            eventually("the first ask parks its dump at the fake bus", || {
                dump_count(&log) > parked
            });
            let second = std::thread::spawn({
                let socket = socket.clone();
                let token = token.clone();
                move || send_request(&socket, &worker_requests_request(2, TASK, Some(&token)))
            });

            if round == 1 {
                // A status while the dump is parked is answered by the owner loop, which stands ready for the other
                // tasks' traffic; the answer itself is the state the test waits for, not the clock. Every release
                // still lies unwritten, so the parked dump cannot have been answered by itself to have been served.
                let status_of: Arc<std::sync::Mutex<Option<Response>>> = Arc::default();
                let status = std::thread::spawn({
                    let socket = socket.clone();
                    let owner = owner_token(&home);
                    let status_of = Arc::clone(&status_of);
                    move || {
                        let response = send_request(&socket, &status_request(3, Client::Cli, Some(&owner)));
                        status_of.lock().expect("the served status").replace(response);
                    }
                });
                eventually("the status was served while the dump was parked", || {
                    status_of.lock().expect("the served status").is_some()
                });
                let response = status_of
                    .lock()
                    .expect("the served status")
                    .take()
                    .expect("the answered status");
                assert!(
                    matches!(response.result, Outcome::Ok { .. }),
                    "the status was served: {response:?}"
                );
                status.join().expect("the status sender ends");
            }

            // The round's asks are all in flight and will not begin a park once released: the releases that serve
            // every park write in the background as long as the round goes, so a park that records itself after
            // those first lines are written is released as well, and the askers join its answer either way.
            let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let free = std::thread::spawn({
                let release = release.clone();
                let log = log.clone();
                let gone = Arc::clone(&gone);
                move || {
                    while !gone.load(std::sync::atomic::Ordering::Relaxed) {
                        for dumped in 1..=dump_count(&log) {
                            let free = format!("{}-{dumped}", release.display());
                            if !std::fs::exists(&free).unwrap() {
                                std::fs::write(&free, "go on\n").unwrap();
                            }
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            });
            // Ends the release thread even when a step between here and the end of the round fails: the guard holds
            // the thread from the start, so its Drop sets the flag and joins the thread on unwind as well as on
            // success, and it is dropped (reverse order) before the home with the release files is taken away.
            let stop_release = StopReleaseThread {
                gone: Arc::clone(&gone),
                thread: Some(free),
            };
            assert_eq!(
                worker_requests_of(&first.join().expect("the first worker request ends")),
                expect
            );
            assert_eq!(
                worker_requests_of(&second.join().expect("the second worker request ends")),
                expect,
                "both askers are served"
            );
            drop(stop_release);

            // One park for two asks: the second ask coalesced onto the parked one.
            if dump_count(&log) - parked == 1 {
                coalesced = Some(round);
                break;
            }
        }

        assert!(
            coalesced.is_some(),
            "in {COALESCING_PROBE_ROUNDS} rounds the two asks of the same parked dump never shared one park: a second ask that is parked when the other one parks is always coalesced"
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// Reads the history's daemon log rows after the daemon has ended.
    fn daemon_log_rows(home: &Home) -> Vec<agent_core::log::LogEntry> {
        agent_runtime::history::Reader::open(&home.history_file())
            .expect("the daemon wrote history.db")
            .daemon_logs()
            .expect("read daemon_logs")
    }

    /// The rows of one event, in the order they were recorded.
    fn rows_of_event(
        rows: &[agent_core::log::LogEntry],
        event: agent_core::log::LogEvent,
    ) -> Vec<&agent_core::log::LogEntry> {
        rows.iter().filter(|row| row.event() == event).collect()
    }

    /// Runs the `agent` command line as a supervisor: `AGENT_SUPERVISOR_DIR` names `home`'s supervisor `name`.
    fn supervisor_agent(home: &Home, name: &str) -> std::process::Command {
        let mut command = agent();
        command.env("AGENTS_HOME", home.root());
        command.env("AGENT_SUPERVISOR_DIR", supervisor_dir(home, name));
        command
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN");
        command
    }

    /// The directory the supervisor `name` reads its credential from.
    fn supervisor_dir(home: &Home, name: &str) -> PathBuf {
        home.root().join("supervisors").join(name)
    }

    /// Runs `agent log` directly against `home`'s history file, with the times in UTC.
    fn log_from_file(home: &Home, args: &[&str]) -> Output {
        let mut command = agent();
        command
            .env("AGENTS_HOME", home.root())
            .env("TZ", "UTC0")
            .env_remove("AGENT_SUPERVISOR_DIR")
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .arg("log")
            .args(args);
        command.output().unwrap()
    }

    /// Runs `agent log` as the supervisor `name` with `empty_home` as its home: it has no `history.db`, as in the
    /// supervisor's container, while the supervisor's directory and socket belong to `home`.
    fn log_as_supervisor(home: &Home, name: &str, empty_home: &Path, args: &[&str]) -> Output {
        let mut command = supervisor_agent(home, name);
        command
            .env("AGENTS_HOME", empty_home)
            .env("TZ", "UTC0")
            .arg("log")
            .args(args);
        command.output().unwrap()
    }

    /// The `agent log` argument lists whose file and daemon output must match before `until`.
    fn log_cases(until: &str) -> Vec<Vec<&str>> {
        vec![
            vec!["--json", "--utc", "--until", until, "-n", "100"],
            vec![
                "--json",
                "--utc",
                "--until",
                until,
                "-n",
                "100",
                "--supervisor",
                "alpha",
            ],
            vec![
                "--json",
                "--utc",
                "--until",
                until,
                "-n",
                "100",
                "--event",
                "supervisor_requested",
                "--level",
                "info",
                "--grep",
                "reached",
                "--supervisor",
                "alpha",
            ],
            vec!["--utc", "--until", until, "-n", "100", "--supervisor", "alpha"],
            vec!["--json", "--utc", "--until", until, "-n", "1", "--supervisor", "alpha"],
        ]
    }

    /// Waits until the daemon's whole-second clock is past `until`, so a supervisor history request audited after it
    /// lies outside the `--until` comparison.
    fn wait_past_log_time(until: &str) {
        eventually("the clock to pass the latest log timestamp", || {
            agent_core::state::Timestamp::now(&agent_runtime::clock::SystemClock)
                .is_ok_and(|now| now.to_string().as_str() > until)
        });
    }

    #[test]
    fn the_cli_in_a_supervisor_uses_its_socket() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());

        let status = supervisor_agent(&home, "alpha").arg("status").output().unwrap();
        assert!(
            status.status.success(),
            "the supervisor's client makes `agent status`: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        let text = String::from_utf8_lossy(&status.stdout);
        assert!(
            !text.contains("nothing listens"),
            "the supervisor's client found a socket: {text}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let rows = daemon_log_rows(&home);
        let requested = rows_of_event(&rows, agent_core::log::LogEvent::SupervisorRequested);
        let served: Vec<_> = requested
            .iter()
            .filter(|row| row.fields().get("name").and_then(|name| name.as_str()) == Some("alpha"))
            .collect();
        assert!(
            served.iter().any(
                |row| row.fields().get("command").and_then(|c| c.as_str()) == Some("status")
                    && row.fields().get("outcome").and_then(|o| o.as_str()) == Some("served")
            ),
            "the CLI's request under AGENT_SUPERVISOR_DIR was served on supervisor.sock as alpha: {requested:?}"
        );
        assert!(
            !served.iter().any(
                |row| row.fields().get("command").and_then(|c| c.as_str()) == Some("status")
                    && row.fields().get("outcome").and_then(|o| o.as_str()) != Some("served")
            ),
            "the supervisor's status was served, not refused: {requested:?}"
        );
    }

    #[test]
    fn an_empty_supervisor_directory_uses_the_owner_socket() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        eventually("the control socket", || home.socket_file().exists());

        let status = agent()
            .arg("status")
            .env("AGENTS_HOME", home.root())
            .env("AGENT_SUPERVISOR_DIR", "")
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "an empty AGENT_SUPERVISOR_DIR is not a supervisor: {}",
            String::from_utf8_lossy(&status.stderr)
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let rows = daemon_log_rows(&home);
        assert!(
            rows_of_event(&rows, agent_core::log::LogEvent::SupervisorRequested).is_empty(),
            "the command did not use supervisor.sock: {rows:?}"
        );
    }

    #[test]
    fn a_supervisor_notice_names_the_supervisor() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        std::fs::write(
            home.config_file(),
            base.replace(
                "[supervisors.alpha]\ncli = \"claude\"",
                "[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"notify\"]",
            ),
        )
        .unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let token = supervisor_token(&home, "alpha");

        let mut request = Request::new(
            RequestId(7),
            Client::Cli,
            ProtocolCommand::Notify(NotifyRequest {
                title: "Unblocked the round".to_owned(),
                text: "The round waits for nothing now.".to_owned(),
            }),
        );
        request.token = Some(ControlToken::new(token));
        let response = send_request(&socket, &request);
        assert!(
            matches!(response.result, Outcome::Ok { .. }),
            "a supervisor with the notify permission is served: {}",
            match &response.result {
                Outcome::Error { error } => error.message.clone(),
                Outcome::Ok { .. } => String::new(),
            }
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let notifications: Vec<_> = std::fs::read_dir(home.root().join("notifications"))
            .expect("the daemon files notifications")
            .collect::<Result<_, _>>()
            .unwrap();
        let text: Vec<_> = notifications
            .iter()
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect();
        assert!(
            text.iter().any(|file| file.starts_with("Unblocked the round\n")),
            "the notification's title is its first line: {text:?}"
        );
        assert!(
            text.iter().any(|file| file.contains("From: supervisor alpha")),
            "the notification names the supervisor it came from: {text:?}"
        );
    }

    fn outcome_of(row: &agent_core::log::LogEntry) -> &str {
        row.fields()
            .get("outcome")
            .and_then(|value| value.as_str())
            .unwrap_or("")
    }

    #[test]
    fn every_supervisor_request_is_in_the_history_refused_ones_too() {
        let (_dir, home) = supervisor_home(&["alpha", "beta"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let alpha = supervisor_token(&home, "alpha");
        let beta = supervisor_token(&home, "beta");

        let mut refused = Request::new(
            RequestId(1),
            Client::Cli,
            ProtocolCommand::Notify(NotifyRequest {
                title: "t".to_owned(),
                text: "x".to_owned(),
            }),
        );
        refused.token = Some(ControlToken::new(beta));
        let served = send_request(&socket, &status_request(2, Client::Cli, Some(&alpha)));
        let refused_answer = send_request(&socket, &refused);
        let no_token = send_request(&socket, &status_request(3, Client::Cli, None));

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(
            matches!(served.result, Outcome::Ok { .. }),
            "the request of a configured supervisor is served: {served:?}"
        );
        assert!(
            matches!(
                refusal_message(&refused_answer),
                message if message.contains("notify")
            ),
            "the unpermitted notify of beta is refused: the answer was an error"
        );
        assert!(
            matches!(no_token.result, Outcome::Error { .. }),
            "a request without a token is refused: {no_token:?}"
        );

        let rows = daemon_log_rows(&home);
        let requested = rows_of_event(&rows, agent_core::log::LogEvent::SupervisorRequested);
        assert!(
            requested.len() == 3,
            "the three supervisor requests are in the history: {requested:?}"
        );
        assert!(
            requested.iter().any(|row| outcome_of(row) == "served"
                && row.fields().get("name").and_then(|value| value.as_str()) == Some("alpha")
                && row.fields().get("command").and_then(|value| value.as_str()) == Some("status")),
            "the served request is in the history with its name and command: {requested:?}"
        );
        assert!(
            requested.iter().any(
                |row| row.fields().get("name").and_then(|value| value.as_str()) == Some("beta")
                    && row.fields().get("command").and_then(|value| value.as_str()) == Some("notify")
                    && outcome_of(row) == "refused_permission"
            ),
            "the refused notify of a supervisor is in the history under its name: {requested:?}"
        );
        assert!(
            requested.iter().any(|row| row.fields().get("name").is_none()
                && row.fields().get("command").and_then(|value| value.as_str()) == Some("status")
                && outcome_of(row).contains("refused")),
            "the request without a token is in the history without a name: {requested:?}"
        );
    }

    #[test]
    fn every_supervisor_request_without_a_token_is_audited_as_refused_without_a_token() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());

        let answer = send_request(&socket, &status_request(1, Client::Cli, None));
        assert!(
            matches!(answer.result, Outcome::Error { .. }),
            "a request without a token is refused: {answer:?}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let rows = daemon_log_rows(&home);
        let requested = rows_of_event(&rows, agent_core::log::LogEvent::SupervisorRequested);
        assert_eq!(requested.len(), 1, "one supervisor request is audited: {requested:?}");
        let row = &requested[0];
        assert_eq!(outcome_of(row), "refused_without_a_token");
        assert!(row.fields().get("name").is_none(), "no supervisor is named: {row:?}");
        assert_eq!(
            row.fields().get("command").and_then(|value| value.as_str()),
            Some("status")
        );
    }

    #[test]
    fn a_supervisor_notice_outside_the_bounds_is_refused() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        std::fs::write(
            home.config_file(),
            base.replace(
                "[supervisors.alpha]\ncli = \"claude\"",
                "[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"notify\"]",
            ),
        )
        .unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let token = supervisor_token(&home, "alpha");

        let mut request = Request::new(
            RequestId(5),
            Client::Cli,
            ProtocolCommand::Notify(NotifyRequest {
                title: "t".repeat(121),
                text: "The round waits for nothing now.".to_owned(),
            }),
        );
        request.token = Some(ControlToken::new(token));
        let answer = send_request(&socket, &request);
        assert!(
            matches!(answer.result, Outcome::Error { .. }),
            "the notice that is too long is refused: {answer:?}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_notice_outside_the_bounds_is_invalid_and_files_nothing() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        std::fs::write(
            home.config_file(),
            base.replace(
                "[supervisors.alpha]\ncli = \"claude\"",
                "[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"notify\"]",
            ),
        )
        .unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let token = supervisor_token(&home, "alpha");

        let mut request = Request::new(
            RequestId(8),
            Client::Cli,
            ProtocolCommand::Notify(NotifyRequest {
                title: "t".repeat(121),
                text: "ok".to_owned(),
            }),
        );
        request.token = Some(ControlToken::new(token));
        let answer = send_request(&socket, &request);
        match answer.result {
            Outcome::Error { error } => assert_eq!(error.kind, FailureKind::Invalid, "{error:?}"),
            other @ Outcome::Ok { .. } => panic!("expected an invalid failure: {other:?}"),
        }

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let entries = match std::fs::read_dir(home.root().join("notifications")) {
            Ok(entries) => entries.collect::<Result<Vec<_>, _>>().unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("cannot read notifications: {error}"),
        };
        assert!(
            entries.is_empty(),
            "a refused notice files no notification: {entries:?}"
        );
    }

    #[test]
    fn a_supervisor_notice_accepts_a_unicode_title_at_the_bound() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        std::fs::write(
            home.config_file(),
            base.replace(
                "[supervisors.alpha]\ncli = \"claude\"",
                "[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"notify\"]",
            ),
        )
        .unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let token = supervisor_token(&home, "alpha");
        let title = "é".repeat(120);

        let mut request = Request::new(
            RequestId(6),
            Client::Cli,
            ProtocolCommand::Notify(NotifyRequest {
                title: title.clone(),
                text: "ok".to_owned(),
            }),
        );
        request.token = Some(ControlToken::new(token));
        let answer = send_request(&socket, &request);
        assert!(
            matches!(answer.result, Outcome::Ok { .. }),
            "hostctl's 120-character title bound includes non-ASCII text: {answer:?}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let notifications: Vec<_> = std::fs::read_dir(home.root().join("notifications"))
            .expect("the daemon files notifications")
            .collect::<Result<_, _>>()
            .unwrap();
        let text: Vec<_> = notifications
            .iter()
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect();
        assert!(
            text.iter().any(|file| file.starts_with(&format!("{title}\n"))),
            "the whole title is the notification's first line: {text:?}"
        );
    }

    #[test]
    fn a_supervisor_notice_is_rate_limited_per_supervisor() {
        let (_dir, home) = supervisor_home(&["alpha", "beta"]);
        let base = std::fs::read_to_string(home.config_file()).unwrap();
        let configured = base
            .replace(
                "[supervisors.alpha]\ncli = \"claude\"",
                "[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"notify\"]",
            )
            .replace(
                "[supervisors.beta]\ncli = \"claude\"",
                "[supervisors.beta]\ncli = \"claude\"\npermissions = [\"notify\"]",
            );
        std::fs::write(home.config_file(), configured).unwrap();
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let alpha = supervisor_token(&home, "alpha");
        let beta = supervisor_token(&home, "beta");

        let notify = |id: u64, token: &str, title: &str| {
            let mut request = Request::new(
                RequestId(id),
                Client::Cli,
                ProtocolCommand::Notify(NotifyRequest {
                    title: title.to_owned(),
                    text: "ok".to_owned(),
                }),
            );
            request.token = Some(ControlToken::new(token.to_owned()));
            request
        };

        for n in 0..30u64 {
            let answer = send_request(&socket, &notify(100 + n, &alpha, &format!("alpha notice {n}")));
            assert!(
                matches!(
                    answer.result,
                    Outcome::Ok {
                        reply: agent_core::protocol::Reply::Notified { .. }
                    }
                ),
                "notice {n} of alpha is admitted: {answer:?}"
            );
        }
        let refused = send_request(&socket, &notify(200, &alpha, "alpha notice 30"));
        match refused.result {
            Outcome::Error { error } => {
                assert_eq!(error.kind, FailureKind::Refused, "{error:?}");
                assert!(
                    error.message.contains("notifications an hour"),
                    "the refusal names the hourly limit: {error:?}"
                );
            }
            other @ Outcome::Ok { .. } => panic!("the 31st notice of alpha in the hour is refused: {other:?}"),
        }
        let beta_answer = send_request(&socket, &notify(201, &beta, "beta notice 0"));
        assert!(
            matches!(
                beta_answer.result,
                Outcome::Ok {
                    reply: agent_core::protocol::Reply::Notified { .. }
                }
            ),
            "the limit of alpha does not limit beta: {beta_answer:?}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let notifications: Vec<_> = std::fs::read_dir(home.root().join("notifications"))
            .expect("the daemon files notifications")
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert_eq!(
            notifications.len(),
            31,
            "thirty of alpha and one of beta are filed: {notifications:?}"
        );
        assert!(
            notifications.iter().any(|file| file.starts_with("alpha notice 29\n")),
            "the 30th notice is filed: {notifications:?}"
        );
        assert!(
            notifications.iter().any(|file| file.starts_with("beta notice 0\n")),
            "the notice of beta is filed: {notifications:?}"
        );
        assert!(
            !notifications.iter().any(|file| file.starts_with("alpha notice 30\n")),
            "the refused 31st notice files nothing: {notifications:?}"
        );
    }

    #[test]
    fn the_log_through_the_daemon_matches_the_log_of_the_file() {
        use agent_core::log::LogEvent;
        use agent_runtime::history::{LogFilter, LogWindow, Reader};

        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let alpha = supervisor_token(&home, "alpha");
        let served = send_request(&socket, &status_request(1, Client::Cli, Some(&alpha)));
        assert!(
            matches!(served.result, Outcome::Ok { .. }),
            "the supervisor's status is served: {served:?}"
        );
        let anonymous = send_request(&socket, &status_request(2, Client::Cli, None));
        assert!(
            matches!(anonymous.result, Outcome::Error { .. }),
            "a request without a token is refused: {anonymous:?}"
        );
        let filter = LogFilter {
            event: Some(LogEvent::SupervisorRequested),
            ..LogFilter::default()
        };
        eventually("the supervisor requests in the history", || {
            Reader::open(&home.history_file())
                .ok()
                .and_then(|reader| reader.log_rows(&filter, LogWindow::Newest(100)).ok())
                .is_some_and(|rows| rows.len() >= 2)
        });
        let rows = Reader::open(&home.history_file())
            .unwrap()
            .log_rows(&filter, LogWindow::Newest(100))
            .unwrap();
        // The logs of the daemon are audited too, after this moment; `--until` keeps the comparison to the requests
        // recorded before it, so the two logs see the same rows.
        let until = rows
            .iter()
            .map(agent_core::log::LogEntry::at)
            .max()
            .unwrap()
            .to_string();
        wait_past_log_time(&until);
        let empty = tempfile::tempdir().unwrap();
        let empty_home = empty.path().canonicalize().unwrap();
        let cases = log_cases(&until);
        for args in &cases {
            let direct = log_from_file(&home, args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "the direct log succeeds for {args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "the log through the daemon succeeds for {args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "the log through the daemon matches the log of the file for {args:?}"
            );
        }
        let filtered = log_as_supervisor(
            &home,
            "alpha",
            &empty_home,
            &[
                "--json",
                "--utc",
                "--until",
                &until,
                "-n",
                "100",
                "--supervisor",
                "alpha",
            ],
        );
        let filtered = String::from_utf8(filtered.stdout).unwrap();
        assert!(!filtered.is_empty(), "--supervisor alpha shows alpha's rows");
        assert!(filtered.contains("\"name\":\"alpha\""), "{filtered}");
        assert!(
            !filtered.contains("refused_without_a_token"),
            "--supervisor alpha leaves out requests that carried no name: {filtered}"
        );

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_may_read_the_history() {
        use agent_core::log::LogEvent;
        use agent_runtime::history::{LogFilter, LogWindow, Reader};

        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let alpha = supervisor_token(&home, "alpha");
        let status = send_request(&socket, &status_request(1, Client::Cli, Some(&alpha)));
        assert!(
            matches!(status.result, Outcome::Ok { .. }),
            "the supervisor's status is served: {status:?}"
        );
        let filter = LogFilter {
            event: Some(LogEvent::SupervisorRequested),
            ..LogFilter::default()
        };
        eventually("the supervisor request in the history", || {
            Reader::open(&home.history_file())
                .ok()
                .and_then(|reader| reader.log_rows(&filter, LogWindow::Newest(10)).ok())
                .is_some_and(|rows| !rows.is_empty())
        });

        let query = HistoryQuery {
            event: Some(LogEvent::SupervisorRequested),
            supervisor: Some("alpha".parse().unwrap()),
            ..HistoryQuery::newest(100)
        };
        let mut request = Request::new(
            RequestId(7),
            Client::Cli,
            ProtocolCommand::History(HistoryRequest { query }),
        );
        request.token = Some(ControlToken::new(alpha.clone()));
        let answer = send_request(&socket, &request);
        let rows = match answer.result {
            Outcome::Ok {
                reply: Reply::History { rows, .. },
            } => rows,
            other => panic!("a supervisor without permissions reads the history: {other:?}"),
        };
        assert!(!rows.is_empty(), "the supervisor's own request is in the history");
        assert!(
            rows.iter().all(|row| row.event == LogEvent::SupervisorRequested
                && row.fields.get("name").and_then(|value| value.as_str()) == Some("alpha")),
            "the rows are alpha's supervisor requests: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.fields.get("command").and_then(|value| value.as_str()) == Some("status")),
            "the status request of alpha is among them: {rows:?}"
        );
        eventually("the history request audited", || {
            Reader::open(&home.history_file())
                .ok()
                .and_then(|reader| reader.log_rows(&filter, LogWindow::Newest(100)).ok())
                .is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row.fields().get("command").and_then(|value| value.as_str()) == Some("history")
                            && row.fields().get("outcome").and_then(|value| value.as_str()) == Some("served")
                            && row.fields().get("name").and_then(|value| value.as_str()) == Some("alpha")
                    })
                })
        });

        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// Writes a team, a task's run with a command step, a daemon row and the run's usage into `home`'s history.
    fn seed_recorded_run(home: &Home) -> (agent_core::ids::TaskId, agent_core::ids::RunId) {
        use std::collections::BTreeMap;
        use std::num::NonZeroU32;

        use agent_core::cli::{ActivityEvent, RunUsage};
        use agent_core::history::{AgentIdentity, Cut, MaxTextBytes, Record, RunStart, RunWhy, Step, TeamStart};
        use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
        use agent_core::kinds::{CliKind, Role, Tier};
        use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
        use agent_core::state::Timestamp;
        use agent_runtime::history::{HistoryDb, RunUsageRecord, Store};

        let at = |second: u32| -> Timestamp {
            format!("2026-11-21T12:50:{second:02}Z")
                .parse()
                .expect("a literal time is valid")
        };
        let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
        let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
        let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
        let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
        let prompt = (1..=8)
            .map(|line| format!("prompt line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).expect("the history opens");
        db.write(&[
            Record::Team(Box::new(TeamStart {
                team: team.clone(),
                at: at(0),
                repo: "example".to_owned(),
                base_branch: "main".parse().expect("a literal branch is valid"),
                merge: agent_core::state::MergeMode::NoMerge,
                task_list: String::new(),
                plan: Vec::new(),
            })),
            Record::Run(Box::new(RunStart {
                run: run.clone(),
                team: team.clone(),
                task: task.clone(),
                at: at(1),
                agent: AgentIdentity {
                    name: "claude-1".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Claude,
                    model: None,
                },
                role: Role::Solo,
                rounds: vec![round.clone()],
                why: RunWhy::FirstRun,
                prompt,
                worktree: "/home/example/worktrees/example/task"
                    .parse()
                    .expect("a literal path is valid"),
                branch: "agents/example/task".parse().expect("a literal branch is valid"),
                session: None,
            })),
        ])
        .expect("the team and run are written");
        db.write(&[Record::Step(Box::new(Step {
            run: run.clone(),
            number: NonZeroU32::new(1).expect("a step number starts at one"),
            at: at(2),
            event: ActivityEvent::Command("cargo test --all".to_owned()),
        }))])
        .expect("the step is written");
        db.write_logs(&[LogRecord {
            at: at(3),
            module: "test".to_owned(),
            event: LogEvent::TaskStatusChanged,
            team: Some(LogTeamScope::new(team, [round])),
            task: Some(LogTaskScope::new(task.clone(), Some(run.clone()))),
            message: "ordinary row".to_owned(),
            fields: BTreeMap::new(),
            cut: Cut::default(),
        }])
        .expect("the row is written");
        db.write_usage(&[RunUsageRecord {
            run: run.clone(),
            usage: RunUsage {
                first_context: Some(10),
                last_context: Some(20),
                tokens_written: Some(30),
                cost_usd: Some(0.5),
            },
        }])
        .expect("the usage is written");
        (task, run)
    }

    /// Inserts three outside calls of `task` into `home`'s history, one a minute apart; the middle one failed.
    fn seed_outside_calls(home: &Home, task: &agent_core::ids::TaskId) {
        let connection = rusqlite::Connection::open(home.history_file()).expect("the history opens");
        let rows = [
            (
                "2026-11-21T12:50:00Z",
                "git",
                "fetch",
                r#"["fetch","origin","main"]"#,
                Some(0_i64),
                "ok",
                "",
            ),
            (
                "2026-11-21T12:50:01Z",
                "git",
                "ls-tree",
                r#"["ls-tree","abc123"]"#,
                Some(128_i64),
                "failed",
                "fatal: bad object\nmore",
            ),
            (
                "2026-11-21T12:50:02Z",
                "agentbus",
                "board add",
                r#"["board","add"]"#,
                Some(0_i64),
                "ok",
                "",
            ),
        ];
        for (at, tool, operation, args, code, outcome, stderr) in rows {
            connection
                .execute(
                    "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,\
                     stdout,stdout_bytes,stderr,stderr_bytes) VALUES(?1,?2,?3,?4,NULL,NULL,?5,NULL,5,?6,?7,'',0,?8,?9)",
                    rusqlite::params![
                        at,
                        tool,
                        operation,
                        args,
                        task.as_str(),
                        code,
                        outcome,
                        stderr,
                        i64::try_from(stderr.len()).expect("the stderr length fits"),
                    ],
                )
                .expect("the call is written");
        }
    }

    /// Inserts one later outside call of `task` into `home`'s history and returns its id.
    fn insert_later_call(home: &Home, task: &agent_core::ids::TaskId) -> i64 {
        let connection = rusqlite::Connection::open(home.history_file()).expect("the history opens");
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
                 stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-21T12:50:03Z','git','push',\
                 '[\"push\",\"origin\",\"main\"]',NULL,NULL,?1,NULL,5,0,'ok','',0,'',0)",
                rusqlite::params![task.as_str()],
            )
            .expect("the later call is written");
        connection.last_insert_rowid()
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the recorded-run parity test drives the file and daemon paths and every output format in one flow"
    )]
    fn the_log_through_the_daemon_matches_the_log_of_a_recorded_run() {
        use agent_core::log::LogEvent;
        use agent_runtime::history::{LogFilter, LogWindow, Reader};

        let (_dir, home) = supervisor_home(&["alpha"]);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        let alpha = supervisor_token(&home, "alpha");
        let served = send_request(&socket, &status_request(1, Client::Cli, Some(&alpha)));
        assert!(
            matches!(served.result, Outcome::Ok { .. }),
            "the supervisor's status is served: {served:?}"
        );
        let (task, run) = seed_recorded_run(&home);
        let filter = LogFilter {
            task: Some(task.clone()),
            ..LogFilter::default()
        };
        let rows = Reader::open(&home.history_file())
            .expect("the history opens")
            .log_rows(&filter, LogWindow::Newest(100))
            .expect("the task's rows are read");
        assert_eq!(rows.len(), 1, "the seeded ordinary row is in the history: {rows:?}");
        assert_eq!(rows[0].event(), LogEvent::TaskStatusChanged);
        let until = rows[0].at().to_string();
        let task_text = task.as_str();
        let run_text = run.as_str();
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let cases = vec![
            vec!["--utc", "--until", &until, "-n", "100", "--task", task_text],
            vec![
                "--utc",
                "--until",
                &until,
                "-n",
                "100",
                "--task",
                task_text,
                "--prompts",
            ],
            vec!["--utc", "--until", &until, "-n", "100", "--task", task_text, "--full"],
            vec!["--json", "--utc", "--until", &until, "-n", "100", "--task", task_text],
            vec!["--utc", "--until", &until, "-n", "100", "--run", run_text],
            vec!["--utc", "--until", &until, "-n", "2", "--task", task_text],
            vec![
                "--utc",
                "--until",
                &until,
                "-n",
                "100",
                "--task",
                task_text,
                "--no-steps",
            ],
        ];
        for args in &cases {
            let direct = log_from_file(&home, args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "the direct log succeeds for {args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "the log through the daemon succeeds for {args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "the log through the daemon matches the log of the file for {args:?}"
            );
        }
        let direct_prompts = log_from_file(&home, &["--utc", "--until", &until, "--task", task_text, "--prompts"]);
        let direct_text = String::from_utf8(direct_prompts.stdout).expect("the direct log is text");
        assert!(
            direct_text.contains("prompt line 8"),
            "the whole prompt is in the direct text: {direct_text}"
        );
        assert!(direct_text.contains("cargo test --all"), "{direct_text}");
        for args in [
            vec![
                "--utc",
                "--until",
                &until,
                "-n",
                "100",
                "--task",
                task_text,
                "--supervisor",
                "alpha",
            ],
            vec![
                "--json",
                "--utc",
                "--until",
                &until,
                "-n",
                "100",
                "--task",
                task_text,
                "--supervisor",
                "alpha",
            ],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            assert!(
                direct.stdout.is_empty(),
                "an ordinary run has no row or step for --supervisor alpha: {}",
                String::from_utf8_lossy(&direct.stdout)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert!(
                through.stdout.is_empty(),
                "the daemon's log has no row or step for --supervisor alpha: {}",
                String::from_utf8_lossy(&through.stdout)
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// A history time `offset` seconds after 2026-11-21T12:50:00Z.
    fn history_time(offset: u32) -> agent_core::state::Timestamp {
        let seconds = offset % 60;
        let total_minutes = 50 + offset / 60;
        let hour = 12 + total_minutes / 60;
        let minute = total_minutes % 60;
        format!("2026-11-21T{hour:02}:{minute:02}:{seconds:02}Z")
            .parse()
            .expect("a literal time is valid")
    }

    /// Starts the daemon of a home with the named supervisors and waits for its supervisor socket.
    fn supervisor_daemon(names: &[&str]) -> (tempfile::TempDir, Home, Daemon) {
        let (dir, home) = supervisor_home(names);
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        (dir, home, daemon)
    }

    /// Starts the daemon of a home with the named supervisors and a year of outside-call retention, and waits for its
    /// supervisor socket.
    fn supervisor_daemon_keeping_calls(names: &[&str]) -> (tempfile::TempDir, Home, Daemon) {
        let (dir, home) = supervisor_home(names);
        let config = std::fs::read_to_string(home.config_file()).expect("the config reads");
        std::fs::write(home.config_file(), format!("{config}\n[log]\ncalls_keep_days = 365\n"))
            .expect("the config writes");
        let daemon = start_daemon(&home);
        let socket = supervisor_socket(&home);
        eventually("the supervisor socket", || socket.exists());
        (dir, home, daemon)
    }

    /// Seeds `count` daemon log rows on `task`, each with a message of `bytes` bytes, and returns the time of the last.
    fn seed_task_rows(
        home: &Home,
        task: &agent_core::ids::TaskId,
        count: usize,
        bytes: usize,
    ) -> agent_core::state::Timestamp {
        use agent_core::history::{Cut, MaxTextBytes};
        use agent_core::log::{LogEvent, LogRecord, LogTaskScope};
        use agent_runtime::history::{HistoryDb, Store};

        let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).expect("the history opens");
        let message = "x".repeat(bytes);
        let records: Vec<LogRecord> = (0..count)
            .map(|index| LogRecord {
                at: history_time(100 + u32::try_from(index).unwrap()),
                module: "test".to_owned(),
                event: LogEvent::TaskStatusChanged,
                team: None,
                task: Some(LogTaskScope::new(task.clone(), None)),
                message: message.clone(),
                fields: std::collections::BTreeMap::new(),
                cut: Cut::default(),
            })
            .collect();
        db.write_logs(&records).expect("the rows are written");
        history_time(100 + u32::try_from(count).unwrap())
    }

    /// Seeds a team and run with `steps` command steps of `bytes` bytes each and one row of the task.
    fn seed_large_steps(
        home: &Home,
        steps: usize,
        bytes: usize,
    ) -> (
        agent_core::ids::TaskId,
        agent_core::ids::RunId,
        agent_core::state::Timestamp,
    ) {
        use std::collections::BTreeMap;
        use std::num::NonZeroU32;

        use agent_core::cli::ActivityEvent;
        use agent_core::history::{AgentIdentity, Cut, MaxTextBytes, Record, RunStart, RunWhy, Step, TeamStart};
        use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
        use agent_core::kinds::{CliKind, Role, Tier};
        use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
        use agent_runtime::history::{HistoryDb, Store};

        let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
        let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
        let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
        let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
        let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).expect("the history opens");
        db.write(&[
            Record::Team(Box::new(TeamStart {
                team: team.clone(),
                at: history_time(0),
                repo: "example".to_owned(),
                base_branch: "main".parse().expect("a literal branch is valid"),
                merge: agent_core::state::MergeMode::NoMerge,
                task_list: String::new(),
                plan: Vec::new(),
            })),
            Record::Run(Box::new(RunStart {
                run: run.clone(),
                team: team.clone(),
                task: task.clone(),
                at: history_time(1),
                agent: AgentIdentity {
                    name: "claude-1".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Claude,
                    model: None,
                },
                role: Role::Solo,
                rounds: vec![round.clone()],
                why: RunWhy::FirstRun,
                prompt: "a prompt".to_owned(),
                worktree: "/home/example/worktrees/example/task"
                    .parse()
                    .expect("a literal path is valid"),
                branch: "agents/example/task".parse().expect("a literal branch is valid"),
                session: None,
            })),
        ])
        .expect("the team and run are written");
        let text = "s".repeat(bytes);
        let bodies: Vec<Record> = (1..=steps)
            .map(|index| {
                Record::Step(Box::new(Step {
                    run: run.clone(),
                    number: NonZeroU32::new(u32::try_from(index).unwrap()).expect("a step number starts at one"),
                    at: history_time(2 + u32::try_from(index).unwrap()),
                    event: ActivityEvent::Command(text.clone()),
                }))
            })
            .collect();
        db.write(&bodies).expect("the steps are written");
        db.write_logs(&[LogRecord {
            at: history_time(2 + u32::try_from(steps).unwrap()),
            module: "test".to_owned(),
            event: LogEvent::TaskStatusChanged,
            team: Some(LogTeamScope::new(team, [round])),
            task: Some(LogTaskScope::new(task.clone(), Some(run.clone()))),
            message: "ordinary row".to_owned(),
            fields: BTreeMap::new(),
            cut: Cut::default(),
        }])
        .expect("the row is written");
        (task, run, history_time(2 + u32::try_from(steps).unwrap()))
    }

    /// Seeds `count` runs whose prompts of `prompt_bytes` bytes together pass the 4 MiB answer budget, each with an
    /// end row and usage; returns the time after the last row.
    fn seed_row_only_runs(home: &Home, count: u32, prompt_bytes: usize) -> agent_core::state::Timestamp {
        use std::collections::BTreeMap;

        use agent_core::cli::RunUsage;
        use agent_core::history::{AgentIdentity, Cut, MaxTextBytes, Record, RunStart, RunWhy, TeamStart};
        use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
        use agent_core::kinds::{CliKind, Role, Tier};
        use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
        use agent_runtime::history::{HistoryDb, RunUsageRecord, Store};

        let team: TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
        let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
        let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
        let prompt = "p".repeat(prompt_bytes);
        let mut records = vec![Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at: history_time(0),
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: agent_core::state::MergeMode::NoMerge,
            task_list: String::new(),
            plan: Vec::new(),
        }))];
        let mut rows = Vec::new();
        let mut usages = Vec::new();
        for number in 1..=count {
            let run: RunId = format!("run-20261121-132909-{number:04}")
                .parse()
                .expect("a literal id is valid");
            records.push(Record::Run(Box::new(RunStart {
                run: run.clone(),
                team: team.clone(),
                task: task.clone(),
                at: history_time(number),
                agent: AgentIdentity {
                    name: "claude-1".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Claude,
                    model: None,
                },
                role: Role::Solo,
                rounds: vec![round.clone()],
                why: RunWhy::FirstRun,
                prompt: prompt.clone(),
                worktree: "/home/example/worktrees/example/task"
                    .parse()
                    .expect("a literal path is valid"),
                branch: "agents/example/task".parse().expect("a literal branch is valid"),
                session: None,
            })));
            rows.push(LogRecord {
                at: history_time(number),
                module: "test".to_owned(),
                event: LogEvent::RunEnded,
                team: Some(LogTeamScope::new(team.clone(), [round.clone()])),
                task: Some(LogTaskScope::new(task.clone(), Some(run.clone()))),
                message: format!("run {number} ended"),
                fields: BTreeMap::new(),
                cut: Cut::default(),
            });
            usages.push(RunUsageRecord {
                run,
                usage: RunUsage {
                    first_context: Some(u64::from(number)),
                    last_context: Some(u64::from(number)),
                    tokens_written: Some(u64::from(number)),
                    cost_usd: Some(0.25),
                },
            });
        }
        let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).expect("the history opens");
        db.write(&records).expect("the runs are written");
        db.write_logs(&rows).expect("the rows are written");
        db.write_usage(&usages).expect("the usage is written");
        history_time(count + 1)
    }

    #[test]
    fn row_only_runs_past_the_answer_budget_match_the_file_through_the_daemon() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let count = 60;
        let until = seed_row_only_runs(&home, count, 80_000).to_string();
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let args = ["--utc", "--until", &until, "-n", "1000"];
        let direct = log_from_file(&home, &args);
        assert_eq!(
            direct.status.code(),
            Some(0),
            "the direct log succeeds: {}",
            String::from_utf8_lossy(&direct.stderr)
        );
        let direct_text = String::from_utf8(direct.stdout).expect("the direct log is text");
        let last = format!("run-20261121-132909-{count:04}");
        assert!(
            direct_text.contains(&format!(
                "run {last} usage: context first {count}, last {count}; output {count}; cost 0.250000 USD"
            )),
            "the direct text carries the last run's usage: {direct_text}"
        );
        assert!(
            direct_text
                .lines()
                .any(|line| line.contains("(claude-1)") && line.contains(&last)),
            "the direct text carries the last run's subject: {direct_text}"
        );
        let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
        assert_eq!(
            through.status.code(),
            Some(0),
            "the log through the daemon succeeds: {}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&through.stdout),
            direct_text,
            "the daemon prints every row with the same subject and usage as the file"
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn the_daemon_pages_a_log_longer_than_one_history_page() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let task: agent_core::ids::TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
        let until = seed_task_rows(&home, &task, 1003, 16).to_string();
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        for args in [
            vec![
                "--json",
                "--utc",
                "--until",
                &until,
                "--task",
                task.as_str(),
                "-n",
                "1001",
            ],
            vec!["--utc", "--until", &until, "--task", task.as_str(), "-n", "1001"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_history_page_limit_is_bounded_and_an_oversized_answer_is_refused() {
        use agent_core::protocol::HistoryWindow;

        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let socket = supervisor_socket(&home);
        let alpha = supervisor_token(&home, "alpha");
        let task: agent_core::ids::TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
        let _ = seed_task_rows(&home, &task, 3, 16);
        let request = |id: u64, query: HistoryQuery| {
            let mut request = Request::new(
                RequestId(id),
                Client::Cli,
                ProtocolCommand::History(HistoryRequest { query }),
            );
            request.token = Some(ControlToken::new(alpha.clone()));
            send_request(&socket, &request)
        };
        let too_many = request(
            1,
            HistoryQuery {
                window: HistoryWindow::Newest { limit: 1001 },
                ..HistoryQuery::default()
            },
        );
        match too_many.result {
            Outcome::Error { error } => {
                assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
                assert!(error.message.contains("1000"), "{error:?}");
            }
            other @ Outcome::Ok { .. } => panic!("a limit of 1001 is refused: {other:?}"),
        }
        let full = request(
            2,
            HistoryQuery {
                task: Some(task.clone()),
                window: HistoryWindow::Newest { limit: 1000 },
                ..HistoryQuery::default()
            },
        );
        match full.result {
            Outcome::Ok {
                reply: Reply::History { rows, .. },
            } => assert_eq!(rows.len(), 3, "1000 rows are served"),
            other => panic!("a limit of 1000 is served: {other:?}"),
        }
        let big: agent_core::ids::TaskId = "task-20261121-132909-0002".parse().expect("a literal id is valid");
        let _ = seed_task_rows(&home, &big, 5, 1_000_000);
        let oversized = request(
            3,
            HistoryQuery {
                task: Some(big),
                ..HistoryQuery::newest(10)
            },
        );
        match oversized.result {
            Outcome::Error { error } => {
                assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
                assert!(error.message.contains("exceeds"), "{error:?}");
            }
            other @ Outcome::Ok { .. } => panic!("an answer over 4 MiB is refused: {other:?}"),
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_query_with_large_steps_matches_the_file_for_json_and_one_line() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (task, _run, until) = seed_large_steps(&home, 39, 128 * 1024);
        let until = until.to_string();
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        for args in [
            vec!["--json", "--utc", "--until", &until, "--task", task.as_str(), "-n", "1"],
            vec!["--utc", "--until", &until, "--task", task.as_str(), "-n", "1"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_no_steps_time_filtered_query_prints_nothing_like_the_file() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let args = [
            "--utc",
            "--run",
            run.as_str(),
            "--since",
            "2026-11-21T13:00:00Z",
            "--no-steps",
            "-n",
            "100",
        ];
        let direct = log_from_file(&home, &args);
        assert_eq!(
            direct.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&direct.stderr)
        );
        assert!(direct.stdout.is_empty(), "{}", String::from_utf8_lossy(&direct.stdout));
        let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
        assert_eq!(
            through.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&through.stdout),
            String::from_utf8_lossy(&direct.stdout)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_story_without_a_history_is_read_through_the_daemon() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        for args in [
            vec!["--utc", "--team", "team-20261121-132909-4qem"],
            vec!["--utc", "--round", "round-20261121-132909-q1w2"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let row_args = [
            "--utc",
            "--until",
            "2026-11-21T12:50:05Z",
            "--team",
            "team-20261121-132909-4qem",
            "-n",
            "50",
        ];
        let direct = log_from_file(&home, &row_args);
        assert_eq!(
            direct.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&direct.stderr)
        );
        let through = log_as_supervisor(&home, "alpha", &empty_home, &row_args);
        assert_eq!(
            through.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&through.stdout),
            String::from_utf8_lossy(&direct.stdout)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_story_through_the_daemon_matches_the_file() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        for args in [
            vec!["--utc", "--team", "team-20261121-132909-4qem"],
            vec!["--utc", "--round", "round-20261121-132909-q1w2"],
            vec!["--utc", "--json", "--round", "round-20261121-132909-q1w2"],
            vec!["--utc", "--prompts", "--full", "--team", "team-20261121-132909-4qem"],
            vec!["--utc", "--no-steps", "--round", "round-20261121-132909-q1w2"],
            vec!["--round", "round-20261121-132909-q1w2"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_story_with_an_unknown_zone_matches_the_file() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let args = ["--round", "round-20261121-132909-q1w2"];
        let mut direct_command = agent();
        direct_command
            .env("AGENTS_HOME", home.root())
            .env("TZ", "No/SuchZone")
            .env_remove("AGENT_SUPERVISOR_DIR")
            .env_remove("AGENT_RUN_HOME")
            .env_remove("AGENT_RUN_TASK")
            .env_remove("AGENT_RUN_TOKEN")
            .arg("log")
            .args(args);
        let direct = direct_command.output().unwrap();
        assert_eq!(
            direct.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&direct.stderr)
        );
        let mut through_command = supervisor_agent(&home, "alpha");
        through_command
            .env("AGENTS_HOME", &empty_home)
            .env("TZ", "No/SuchZone")
            .arg("log")
            .args(args);
        let through = through_command.output().unwrap();
        assert_eq!(
            through.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&through.stdout),
            String::from_utf8_lossy(&direct.stdout)
        );
        assert!(
            String::from_utf8_lossy(&direct.stdout).contains(" UTC"),
            "{}",
            String::from_utf8_lossy(&direct.stdout)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_story_of_an_unknown_round_exits_3() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let through = log_as_supervisor(&home, "alpha", &empty_home, &["--round", "round-20261121-132909-zzzz"]);
        assert_eq!(
            through.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert!(
            String::from_utf8_lossy(&through.stderr).contains("the history has no round"),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_story_of_an_unknown_team_exits_3() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let through = log_as_supervisor(&home, "alpha", &empty_home, &["--team", "team-20261121-132909-zzzz"]);
        assert_eq!(
            through.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert!(
            String::from_utf8_lossy(&through.stderr).contains("the history has no team"),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_story_with_a_local_history_does_not_ask_the_daemon() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let args = ["--utc", "--team", "team-20261121-132909-4qem"];
        let direct = log_from_file(&home, &args);
        assert_eq!(
            direct.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&direct.stderr)
        );
        let through = log_as_supervisor(&home, "alpha", home.root(), &args);
        assert_eq!(
            through.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&through.stdout),
            String::from_utf8_lossy(&direct.stdout)
        );
    }

    #[test]
    fn show_and_stats_with_a_local_history_do_not_ask_the_daemon() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        for args in [
            vec!["--utc", "--team", "team-20261121-132909-4qem", "--show", "runs"],
            vec!["--stats"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", home.root(), &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_supervisor_follow_polls_slowly_and_hides_its_own_audit_rows() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let socket = supervisor_socket(&home);
        let alpha = supervisor_token(&home, "alpha");
        let served = send_request(&socket, &status_request(1, Client::Cli, Some(&alpha)));
        assert!(matches!(served.result, Outcome::Ok { .. }), "{served:?}");
        let filter = agent_runtime::history::LogFilter {
            event: Some(agent_core::log::LogEvent::SupervisorRequested),
            ..agent_runtime::history::LogFilter::default()
        };
        let audit_rows = || {
            agent_runtime::history::Reader::open(&home.history_file())
                .ok()
                .and_then(|reader| {
                    reader
                        .log_rows(&filter, agent_runtime::history::LogWindow::Newest(1000))
                        .ok()
                })
                .unwrap_or_default()
        };
        let own_requests = || {
            audit_rows()
                .iter()
                .filter(|row| {
                    row.fields().get("command").and_then(|value| value.as_str()) == Some("history")
                        && row.fields().get("outcome").and_then(|value| value.as_str()) == Some("served")
                        && row.fields().get("name").and_then(|value| value.as_str()) == Some("alpha")
                })
                .count()
        };
        eventually("the audited status request", || !audit_rows().is_empty());
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let mut follow = supervisor_agent(&home, "alpha");
        follow
            .env("AGENTS_HOME", &empty_home)
            .env("TZ", "UTC0")
            .arg("log")
            .args(["--json", "--utc", "--follow", "-n", "1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = follow.spawn().expect("the follow starts");
        let deadline = Instant::now() + PATIENCE;
        while own_requests() < 2 {
            if let Some(status) = child.try_wait().expect("the follow status is checked") {
                let output = child.wait_with_output().expect("the follow output is read");
                panic!(
                    "the follow exited before its second poll ({status:?}): {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the follow's second poll"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            child.try_wait().expect("the follow status is checked").is_none(),
            "the follow is still running after its second poll"
        );
        child.kill().expect("the follow is stopped");
        let output = child.wait_with_output().expect("the follow ends");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            !stdout.contains("\"command\":\"history\""),
            "the follow hides its own audit rows: {stdout}"
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        let requests = own_requests();
        assert!(requests >= 2, "the follow polls again: {requests} history requests");
        assert!(requests <= 8, "the follow polls slowly: {requests} history requests");
    }

    #[test]
    fn every_show_view_through_the_daemon_matches_the_file() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        for view in [
            "tasks",
            "agents",
            "worktrees",
            "runs",
            "prompts",
            "changes",
            "reviews",
            "usage",
            "calls",
        ] {
            for args in [
                vec!["--utc", "--round", "round-20261121-132909-q1w2", "--show", view],
                vec!["--utc", "--json", "--team", "team-20261121-132909-4qem", "--show", view],
            ] {
                let direct = log_from_file(&home, &args);
                assert_eq!(
                    direct.status.code(),
                    Some(0),
                    "{args:?}: {}",
                    String::from_utf8_lossy(&direct.stderr)
                );
                let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
                assert_eq!(
                    through.status.code(),
                    Some(0),
                    "{args:?}: {}",
                    String::from_utf8_lossy(&through.stderr)
                );
                assert_eq!(
                    String::from_utf8_lossy(&through.stdout),
                    String::from_utf8_lossy(&direct.stdout),
                    "{args:?}"
                );
            }
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_show_view_of_a_task_alone_through_the_daemon_matches_the_file() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let args = ["--task", task.as_str(), "--show", "runs", "--utc"];
        let direct = log_from_file(&home, &args);
        assert_eq!(
            direct.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&direct.stderr)
        );
        let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
        assert_eq!(
            through.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&through.stdout),
            String::from_utf8_lossy(&direct.stdout)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    /// Parses the JSON statistics of a `--stats` output, labelled `label` in failures.
    fn stats_json(output: &Output, label: &str) -> serde_json::Value {
        assert_eq!(
            output.status.code(),
            Some(0),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("the {label} statistics are JSON: {error}"))
    }

    /// The `tables` object of a `--stats` JSON document.
    fn stats_tables<'a>(stats: &'a serde_json::Value, label: &str) -> &'a serde_json::Map<String, serde_json::Value> {
        stats
            .get("tables")
            .and_then(serde_json::Value::as_object)
            .unwrap_or_else(|| panic!("the {label} statistics have table counts"))
    }

    /// One table count of a `--stats` JSON document.
    fn stats_count(stats: &serde_json::Value, table: &str, label: &str) -> u64 {
        stats_tables(stats, label)
            .get(table)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_else(|| panic!("the {label} statistics have the {table} count"))
    }

    /// Whether the daemon's startup `daemon_started` row and startup outside call are committed.
    fn startup_history_ready(home: &Home) -> bool {
        let Ok(reader) = agent_runtime::history::Reader::open(&home.history_file()) else {
            return false;
        };
        let Ok(logs) = reader.daemon_logs() else {
            return false;
        };
        let started = logs
            .iter()
            .any(|row| row.event() == agent_core::log::LogEvent::DaemonStarted);
        let calls = agent_runtime::history::CallQuery {
            task: None,
            run: None,
            since: None,
            until: None,
            window: agent_runtime::history::CallWindow::Newest(1),
        };
        started && reader.outside_calls(&calls).is_ok_and(|rows| !rows.is_empty())
    }

    /// Waits for the daemon to audit and serve a `history_view` request.
    fn wait_for_served_history_view(home: &Home) {
        let filter = agent_runtime::history::LogFilter {
            event: Some(agent_core::log::LogEvent::SupervisorRequested),
            ..agent_runtime::history::LogFilter::default()
        };
        eventually("the audited history_view request", || {
            agent_runtime::history::Reader::open(&home.history_file())
                .ok()
                .and_then(|reader| {
                    reader
                        .log_rows(&filter, agent_runtime::history::LogWindow::Newest(1000))
                        .ok()
                })
                .unwrap_or_default()
                .iter()
                .any(|row| {
                    row.fields().get("command").and_then(|value| value.as_str()) == Some("history_view")
                        && row.fields().get("outcome").and_then(|value| value.as_str()) == Some("served")
                })
        });
    }

    #[test]
    fn stats_through_the_daemon_has_the_file_tables() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        eventually("the daemon's startup rows", || startup_history_ready(&home));
        let before = stats_json(&log_from_file(&home, &["--stats"]), "before");
        let through = stats_json(&log_as_supervisor(&home, "alpha", &empty_home, &["--stats"]), "through");
        wait_for_served_history_view(&home);
        let after = stats_json(&log_from_file(&home, &["--stats"]), "after");
        for (label, stats) in [("before", &before), ("through", &through), ("after", &after)] {
            for key in ["bytes", "tables", "oldest"] {
                assert!(stats.get(key).is_some(), "the {label} statistics have {key}: {stats}");
            }
        }
        let before_tables = stats_tables(&before, "before");
        let through_tables = stats_tables(&through, "through");
        let after_tables = stats_tables(&after, "after");
        let mut before_names: Vec<_> = before_tables.keys().collect();
        let mut through_names: Vec<_> = through_tables.keys().collect();
        let mut after_names: Vec<_> = after_tables.keys().collect();
        before_names.sort();
        through_names.sort();
        after_names.sort();
        assert_eq!(through_names, before_names, "the daemon and before table names");
        assert_eq!(after_names, before_names, "the after and before table names");
        let before_logs = stats_count(&before, "daemon_logs", "before");
        let through_logs = stats_count(&through, "daemon_logs", "through");
        let after_logs = stats_count(&after, "daemon_logs", "after");
        assert_eq!(
            after_logs,
            before_logs.saturating_add(1),
            "the served request adds exactly one daemon_logs row: {before_logs} -> {after_logs}"
        );
        let file = if through_logs == before_logs {
            &before
        } else {
            assert_eq!(
                through_logs, after_logs,
                "the daemon's daemon_logs count matches neither the before nor the after snapshot"
            );
            &after
        };
        for (table, count) in stats_tables(file, "file") {
            if table == "daemon_logs" {
                continue;
            }
            assert_eq!(through_tables.get(table), Some(count), "table {table}");
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_show_of_an_unknown_team_exits_3() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let through = log_as_supervisor(
            &home,
            "alpha",
            &empty_home,
            &["--team", "team-20261121-132909-zzzz", "--show", "runs", "--utc"],
        );
        assert_eq!(
            through.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert!(
            String::from_utf8_lossy(&through.stderr).contains("the history has no team"),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_show_of_an_unknown_task_exits_3() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let through = log_as_supervisor(
            &home,
            "alpha",
            &empty_home,
            &["--task", "task-20261121-132909-zzzz", "--show", "runs", "--utc"],
        );
        assert_eq!(
            through.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        assert!(
            String::from_utf8_lossy(&through.stderr).contains("no run of task"),
            "{}",
            String::from_utf8_lossy(&through.stderr)
        );
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn calls_through_the_daemon_match_the_file() {
        let (_dir, home, daemon) = supervisor_daemon_keeping_calls(&["alpha"]);
        let (task, _run) = seed_recorded_run(&home);
        seed_outside_calls(&home, &task);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let args_list = [
            vec!["--calls", "--task", task.as_str(), "--utc"],
            vec!["--calls", "--task", task.as_str(), "--json", "-n", "2"],
            vec![
                "--calls",
                "--task",
                task.as_str(),
                "--since",
                "2026-11-21T12:50:01Z",
                "--utc",
            ],
        ];
        for args in args_list {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_calls_follow_prints_a_later_call_once() {
        let (_dir, home, daemon) = supervisor_daemon_keeping_calls(&["alpha"]);
        let (task, _run) = seed_recorded_run(&home);
        seed_outside_calls(&home, &task);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let mut follow = supervisor_agent(&home, "alpha");
        follow
            .env("AGENTS_HOME", &empty_home)
            .env("TZ", "UTC0")
            .arg("log")
            .args(["--calls", "--task", task.as_str(), "-f", "--utc"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = follow.spawn().expect("the calls follow starts");
        let stdout = child.stdout.take().expect("the follow stdout is piped");
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                let Ok(read) = reader.read_line(&mut line) else {
                    break;
                };
                if read == 0 || sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut lines = Vec::new();
        let wait_for = |lines: &mut Vec<String>, needle: &str| -> Result<(), String> {
            let deadline = Instant::now() + PATIENCE;
            while !lines.iter().any(|line| line.contains(needle)) {
                let remaining = deadline.checked_duration_since(Instant::now()).unwrap_or_default();
                match receiver.recv_timeout(remaining) {
                    Ok(line) => lines.push(line),
                    Err(
                        std::sync::mpsc::RecvTimeoutError::Timeout | std::sync::mpsc::RecvTimeoutError::Disconnected,
                    ) => {
                        return Err(format!(
                            "timed out waiting for {needle:?} in the calls follow; got {lines:?}"
                        ));
                    }
                }
            }
            Ok(())
        };
        if let Err(message) = wait_for(&mut lines, "board add") {
            child.kill().expect("the follow is stopped");
            let output = child.wait_with_output().expect("the follow ends");
            panic!("{message}; child stderr: {}", String::from_utf8_lossy(&output.stderr));
        }
        insert_later_call(&home, &task);
        if let Err(message) = wait_for(&mut lines, "push") {
            child.kill().expect("the follow is stopped");
            let output = child.wait_with_output().expect("the follow ends");
            panic!("{message}; child stderr: {}", String::from_utf8_lossy(&output.stderr));
        }
        child.kill().expect("the follow is stopped");
        let output = child.wait_with_output().expect("the follow ends");
        reader.join().expect("the stdout reader ends");
        while let Ok(line) = receiver.try_recv() {
            lines.push(line);
        }
        assert!(
            output.stderr.is_empty(),
            "the follow wrote to stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        for operation in ["fetch", "ls-tree", "board add", "push"] {
            assert_eq!(
                lines.iter().filter(|line| line.contains(operation)).count(),
                1,
                "the calls follow printed {operation} once: {lines:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn models_and_reminders_through_the_daemon_match_the_file() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        for args in [
            vec!["--models", "--days", "3650"],
            vec!["--models", "--days", "3650", "--json"],
            vec!["--reminders", "--days", "3650"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn no_agent_log_form_of_a_supervisor_names_the_row_form() {
        let (_dir, home, daemon) = supervisor_daemon_keeping_calls(&["alpha"]);
        let (task, _run) = seed_recorded_run(&home);
        seed_outside_calls(&home, &task);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let forms: [&[&str]; 6] = [
            &["--utc", "--team", "team-20261121-132909-4qem"],
            &["--utc", "--team", "team-20261121-132909-4qem", "--show", "runs"],
            &["--stats"],
            &["--calls", "--utc"],
            &["--models", "--days", "3650"],
            &["--reminders", "--days", "3650"],
        ];
        for form in forms {
            let through = log_as_supervisor(&home, "alpha", &empty_home, form);
            let stderr = String::from_utf8_lossy(&through.stderr);
            assert_eq!(through.status.code(), Some(0), "{form:?}: {stderr}");
            assert!(!stderr.contains("no local history.db"), "{form:?}: {stderr}");
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn calls_models_and_reminders_with_a_local_history_do_not_ask_the_daemon() {
        let (_dir, home) = supervisor_home(&["alpha"]);
        let (task, _run) = seed_recorded_run(&home);
        seed_outside_calls(&home, &task);
        for args in [
            vec!["--calls", "--task", task.as_str(), "--utc"],
            vec!["--models", "--days", "3650"],
            vec!["--reminders", "--days", "3650"],
        ] {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", home.root(), &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
    }

    #[test]
    fn calls_through_the_daemon_apply_task_run_and_until_filters() {
        let (_dir, home, daemon) = supervisor_daemon_keeping_calls(&["alpha"]);
        let (task, run) = seed_recorded_run(&home);
        seed_outside_calls(&home, &task);
        let other_task: agent_core::ids::TaskId = "task-20261121-132909-0002".parse().expect("a literal id is valid");
        let connection = rusqlite::Connection::open(home.history_file()).expect("the history opens");
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,\
                 stdout,stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-21T12:50:04Z','git','other task',\
                 '[]',NULL,NULL,?1,NULL,5,0,'ok','',0,'',0)",
                rusqlite::params![other_task.as_str()],
            )
            .expect("the other task's call is written");
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,\
                 stdout,stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-21T12:50:05Z','git','of the run',\
                 '[]',NULL,NULL,?1,?2,5,0,'ok','',0,'',0)",
                rusqlite::params![task.as_str(), run.as_str()],
            )
            .expect("the run's call is written");
        drop(connection);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let args_list = [
            vec!["--calls", "--task", task.as_str(), "--utc"],
            vec!["--calls", "--task", task.as_str(), "--run", run.as_str(), "--utc"],
            vec![
                "--calls",
                "--task",
                task.as_str(),
                "--until",
                "2026-11-21T12:50:01Z",
                "--utc",
            ],
            vec!["--calls", "--until", "2026-11-21T12:50:02Z", "--utc"],
        ];
        for args in args_list {
            let direct = log_from_file(&home, &args);
            assert_eq!(
                direct.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let through = log_as_supervisor(&home, "alpha", &empty_home, &args);
            assert_eq!(
                through.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8_lossy(&through.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&through.stdout),
                String::from_utf8_lossy(&direct.stdout),
                "{args:?}"
            );
        }
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }

    #[test]
    fn a_supervisor_reminders_with_a_scope_fails_on_the_client() {
        let (_dir, home, daemon) = supervisor_daemon(&["alpha"]);
        let (_task, _run) = seed_recorded_run(&home);
        let empty = tempfile::tempdir().expect("a temporary directory");
        let empty_home = empty.path().canonicalize().expect("the temporary directory resolves");
        let through = log_as_supervisor(
            &home,
            "alpha",
            &empty_home,
            &["--reminders", "--round", "round-20261121-132909-q1w2"],
        );
        let stderr = String::from_utf8_lossy(&through.stderr);
        assert_eq!(through.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("--reminders takes no round, team, row filter or format"),
            "{stderr}"
        );
        assert!(!stderr.contains("no local history.db"), "{stderr}");
        let ended = stop(daemon);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
    }
}
