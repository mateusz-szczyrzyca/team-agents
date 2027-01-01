//! Tests of the supervisor's connection to the daemon's supervisor socket, against a fake daemon on a temporary socket.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;

use agent_core::cgroup::RunLimits;
use agent_core::protocol::{Command, ControlToken, Event, EventKind, Frame, Reply, Request, Response};
use agent_core::state::Timestamp;
use agent_runtime::cgroup::CgroupBaseError;
use agent_runtime::cgroup::{CgroupTree, SetupOutcome, setup_tree};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_core::supervise::{Limits, WakeEvent};

use super::run::{ModelRun, RunFailure, wake_loop};
use super::socket::{LinkError, SupervisorLink, read_token};

/// Writes an executable shell script at `path`.
fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod script");
}

/// The account environment of a Claude CLI: `CLAUDE_CONFIG_DIR` under `dir`.
fn claude_account_env(dir: &Path) -> std::collections::BTreeMap<agent_core::config::EnvName, String> {
    let config = dir.join("claude-config");
    std::fs::create_dir_all(&config).expect("create claude config dir");
    [(
        "CLAUDE_CONFIG_DIR".parse().expect("env name"),
        config.display().to_string(),
    )]
    .into_iter()
    .collect()
}

/// A fake cgroup tree in `base` with `limits`, like the daemon's per-run tree.
fn fake_cgroup_tree(base: &Path, limits: RunLimits) -> Arc<CgroupTree> {
    let pid = std::process::id();
    std::fs::create_dir_all(base.join("daemon")).expect("mkdir daemon");
    std::fs::create_dir_all(base.join("runs")).expect("mkdir runs");
    std::fs::write(base.join("cgroup.procs"), format!("{pid}\n")).expect("write procs");
    std::fs::write(base.join("cgroup.controllers"), "memory cpu pids\n").expect("write controllers");
    std::fs::write(base.join("cgroup.subtree_control"), "").expect("write subtree");
    std::fs::write(base.join("daemon/cgroup.procs"), "").expect("write daemon procs");
    std::fs::write(base.join("runs/cgroup.subtree_control"), "").expect("write runs subtree");
    match setup_tree(base, pid, limits) {
        SetupOutcome::Applied(tree) => Arc::new(tree),
        SetupOutcome::NotApplied(error) => panic!("expected applied fake cgroup tree, got {error}"),
    }
}

/// Creates a fake cgroup v2 base that the containment setup accepts on a plain filesystem.
fn fake_cgroup_base(dir: &Path) -> PathBuf {
    let base = dir.join("fake-cgroup");
    std::fs::create_dir_all(base.join("daemon")).expect("create fake cgroup daemon dir");
    std::fs::write(base.join("cgroup.procs"), "1\n").expect("write cgroup.procs");
    std::fs::write(base.join("cgroup.controllers"), "memory cpu pids\n").expect("write cgroup.controllers");
    std::fs::write(base.join("cgroup.subtree_control"), "").expect("write cgroup.subtree_control");
    std::fs::write(base.join("daemon/cgroup.procs"), "").expect("write daemon cgroup.procs");
    base
}

/// Writes a fake `agent sandbox-exec` that records the `--cgroup` directory, emulates cgroupfs `cgroup.procs` and `cgroup.events`, and execs.
fn cgroup_fake_agent(dir: &Path, capture: &Path) -> PathBuf {
    let path = dir.join("fake-cgroup-agent");
    write_executable(
        &path,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --cgroup) cg=\"$2\"; shift 2 ;;\n    --rules) shift 2 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\nprintf '%s\\n' \"$cg\" > {}\nif [ -n \"$cg\" ]; then : > \"$cg/cgroup.procs\"; printf 'populated 0\\n' > \"$cg/cgroup.events\"; fi\nexec \"$@\"\n",
            capture.display()
        ),
    );
    path
}

/// A supervisor home whose fake CLI writes `marker` when started, and its home, prompts directory, arguments and marker.
fn supervisor_run_fixture(dir: &Path) -> (agent_runtime::store::Home, PathBuf, super::SuperviseArgs, PathBuf) {
    let home_root = dir.join("agents-rs");
    let state_dir = dir.join("state");
    std::fs::create_dir_all(home_root.join("rules")).expect("rules dir");
    std::fs::create_dir_all(home_root.join("notifications")).expect("notifications dir");
    std::fs::create_dir_all(home_root.join("supervisors/alpha")).expect("supervisor dir");
    std::fs::create_dir_all(home_root.join("supervisor-socket")).expect("socket dir");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let claude_config = dir.join("claude-config");
    std::fs::create_dir_all(&claude_config).expect("claude config dir");
    let prompts_dir = dir.join("repo/prompts");
    std::fs::create_dir_all(prompts_dir.join("supervisor")).expect("prompts dir");
    std::fs::write(
        prompts_dir.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");
    let marker = dir.join("cli-started");
    let fake_cli = dir.join("fake-claude");
    write_executable(
        &fake_cli,
        &format!("#!/bin/sh\nset -eu\n: > {}\nexit 0\n", marker.display()),
    );
    let agents_toml = format!(
        "[binaries]\n\
         claude = {cli:?}\n\
         [agents.normal]\n\
         cli = \"codex\"\n\
         [investigators.inv]\n\
         cli = \"claude\"\n\
         [tiers]\n\
         normal = [\"normal\"]\n\
         [control]\n\
         require_token = true\n\
         [sandbox]\n\
         mode = \"full\"\n\
         [accounts.alpha]\n\
         owner = \"alpha\"\n\
         [accounts.alpha.env]\n\
         CLAUDE_CONFIG_DIR = {claude_config:?}\n\
         [supervisors.alpha]\n\
         cli = \"claude\"\n\
         account = \"alpha\"\n",
        cli = fake_cli.to_string_lossy().into_owned(),
        claude_config = claude_config.to_string_lossy().into_owned(),
    );
    std::fs::write(home_root.join("agents.toml"), agents_toml).expect("write agents.toml");
    let hostctl_path = state_dir.join("hostctl.toml");
    let hostctl_toml = format!(
        "socket = {sock:?}\nagents_home = {home:?}\nunits = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\nbuild = [\"true\"]\nnotify = [\"true\"]\n\
         wait_minutes = 240\nrestarts_per_hour = 4\nallow_force = false\n",
        sock = dir.join("hostctl.sock").to_string_lossy().into_owned(),
        home = home_root.to_string_lossy().into_owned(),
    );
    std::fs::write(&hostctl_path, hostctl_toml).expect("write hostctl.toml");
    let abs_home =
        agent_core::config::AbsolutePath::try_from(home_root.to_string_lossy().into_owned()).expect("absolute home");
    let home = agent_runtime::store::Home::new(&abs_home);
    let args = super::SuperviseArgs {
        name: "alpha".to_owned(),
        hostctl: hostctl_path,
        cgroup_base: None,
    };
    (home, prompts_dir, args, marker)
}

/// A team summary with one open round per id.
fn team_with_open_rounds(rounds: &[&str]) -> agent_core::protocol::TeamSummary {
    let rounds: Vec<_> = rounds
        .iter()
        .map(|id| serde_json::json!({"id": id, "opened_at": "2026-12-27T00:00:00Z", "state": {"status": "open"}}))
        .collect();
    serde_json::from_value(serde_json::json!({
        "id": "team-20261226-223629-74zz",
        "repo": "team-agents",
        "created_at": "2026-12-27T00:00:00Z",
        "merge": "autopilot",
        "items": {"pending": 0, "in_progress": 0, "in_review": 0, "approved": 0, "done": 0},
        "members": [],
        "rounds": rounds,
    }))
    .expect("team summary")
}

/// A round detail with `waiting` as its wait line.
fn round_detail(round: &str, waiting: Option<&str>) -> agent_core::protocol::RoundDetail {
    serde_json::from_value(serde_json::json!({
        "team": "team-20261226-223629-74zz",
        "round": {"id": round, "opened_at": "2026-12-27T00:00:00Z", "state": {"status": "open"}},
        "tasks": [],
        "waiting": waiting,
    }))
    .expect("round detail")
}

/// Serves a supervisor socket answering subscribe, status and show; returns its task.
fn serve_rounds(
    socket: &Path,
    teams: Vec<agent_core::protocol::TeamSummary>,
    waits: Vec<(&str, &str)>,
) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket).expect("bind fake socket");
    let waits: Vec<(String, String)> = waits
        .into_iter()
        .map(|(round, wait)| (round.to_owned(), wait.to_owned()))
        .collect();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let teams = teams.clone();
            let waits = waits.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(request) = serde_json::from_str::<Request>(&line) else {
                        return;
                    };
                    let reply = match request.command {
                        Command::Subscribe(_) => Reply::Subscribed { teams: vec![] },
                        Command::Status(_) => Reply::Teams { teams: teams.clone() },
                        Command::Show(show) => {
                            let agent_core::protocol::Target::Round(id) = show.target else {
                                return;
                            };
                            let waiting = waits
                                .iter()
                                .find(|(round, _)| round == id.as_str())
                                .map(|(_, wait)| wait.as_str());
                            Reply::Round {
                                round: Box::new(round_detail(id.as_str(), waiting)),
                            }
                        }
                        _ => return,
                    };
                    send_frame(&mut write, &Frame::Response(Response::ok(request.id, reply))).await;
                }
            });
        }
    })
}

/// A run config with a Claude CLI account, a fake sandbox wrapper and the given fake CLI script.
fn sandboxed_config(
    dir: &Path,
    cli: agent_core::kinds::CliKind,
    account_env: std::collections::BTreeMap<agent_core::config::EnvName, String>,
    cli_script: &str,
    run_timeout: std::time::Duration,
) -> super::model::SandboxedRunConfig {
    let work_dir = dir.join("state/work");
    let skills_dir = dir.join("repo/skills");
    let documents_dir = dir.join("supervision/documents");
    let supervisor_dir = dir.join("supervisors/alpha");
    let prompts_dir = dir.join("prompts");
    let bin_dir = dir.join("bin");
    for path in [
        skills_dir.clone(),
        documents_dir.clone(),
        supervisor_dir.clone(),
        prompts_dir.join("supervisor"),
        bin_dir.clone(),
    ] {
        std::fs::create_dir_all(&path).expect("create test dir");
    }
    std::fs::write(
        prompts_dir.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");
    let fake_cli = bin_dir.join("fake-cli");
    write_executable(&fake_cli, cli_script);
    let rules_capture = dir.join("captured-rules.json");
    let fake_agent = bin_dir.join("fake-agent");
    write_executable(
        &fake_agent,
        &format!(
            "#!/bin/sh\nset -eu\n[ \"$1\" = sandbox-exec ] && [ \"$2\" = --rules ] && [ \"$4\" = -- ]\ncp \"$3\" {}\nshift 4\nexec \"$@\"\n",
            rules_capture.display()
        ),
    );
    super::model::SandboxedRunConfig {
        name: "alpha".parse().expect("supervisor name"),
        cli,
        program: fake_cli.to_string_lossy().into_owned().parse().expect("program"),
        model: None,
        extra_args: agent_core::config::CliArgs::default(),
        context: None,
        output: None,
        account_env,
        layout: super::model::RunLayout {
            work_dir,
            skills_dir,
            documents_dir,
            supervisor_documents: Vec::new(),
            project_documents: Vec::new(),
        },
        agents_home: dir.join("agents-rs"),
        supervisor_dir,
        prompts_dir,
        readable_mounts: vec![bin_dir.clone()],
        connectable_sockets: Vec::new(),
        agent_bin: fake_agent,
        run_timeout,
    }
}

/// Writes one frame as a JSON line.
async fn send_frame(write: &mut (impl AsyncWriteExt + Unpin), frame: &Frame) {
    let line = serde_json::to_string(frame).expect("a frame encodes");
    write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .expect("the fake daemon writes");
}

#[tokio::test]
async fn subscribe_sends_the_token_and_reads_the_events() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&socket).expect("bind the fake socket");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("a request line");
        let request: Request = serde_json::from_str(&line).expect("a request");
        send_frame(
            &mut write,
            &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
        )
        .await;
        let question = EventKind::QuestionAsked {
            team: "team-20261226-223629-74zz".parse().expect("a team id"),
            task: "task-20261226-223629-1t4c".parse().expect("a task id"),
            number: std::num::NonZeroU32::MIN,
        };
        let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
        send_frame(&mut write, &Frame::Event(Event::new(at, question))).await;
        request
    });

    let mut link = SupervisorLink::connect(&socket, ControlToken::new("token-alpha".to_owned()))
        .await
        .expect("connect to the fake socket");
    link.subscribe().await.expect("the subscription is accepted");
    let event = link.next_event().await.expect("an event").expect("the event frame");

    let request = server.await.expect("the fake daemon ends");
    assert!(matches!(request.command, Command::Subscribe(_)));
    assert_eq!(request.token, Some(ControlToken::new("token-alpha".to_owned())));
    assert!(matches!(event.event, EventKind::QuestionAsked { .. }));
}

#[tokio::test]
async fn read_token_returns_the_content_of_the_token_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("token"), "token-alpha\n").expect("write the token");

    let token = read_token(dir.path()).await.expect("the token is read");

    assert_eq!(token, ControlToken::new("token-alpha".to_owned()));
}

#[tokio::test]
async fn connect_to_a_missing_socket_is_a_connect_error() {
    let dir = tempfile::tempdir().expect("temp dir");

    let error = SupervisorLink::connect(&dir.path().join("missing.sock"), ControlToken::new("t".to_owned()))
        .await
        .err()
        .expect("no socket to connect to");

    assert!(matches!(error, LinkError::Connect { .. }), "{error}");
}

/// A runner that records the events of each run it is started with.
#[derive(Default)]
struct RecordingRunner {
    /// The events of each run, oldest first.
    runs: std::sync::Mutex<Vec<Vec<WakeEvent>>>,
}

impl ModelRun for RecordingRunner {
    fn run(&self, events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send {
        self.runs.lock().expect("the runs lock").push(events);
        std::future::ready(Ok(()))
    }
}

/// Serves one subscription on `socket`: it answers the subscribe request, sends `frames` and closes the connection.
fn serve_subscription(socket: &Path, frames: Vec<Frame>) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket).expect("bind the fake socket");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("a request line");
        let request: Request = serde_json::from_str(&line).expect("a request");
        send_frame(
            &mut write,
            &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
        )
        .await;
        for frame in &frames {
            send_frame(&mut write, frame).await;
        }
    })
}

/// An event frame that is not a wake-up.
fn team_started_frame() -> Frame {
    let team = "team-20261226-223629-74zz".parse().expect("a team id");
    let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
    Frame::Event(Event::new(at, EventKind::TeamStarted { team }))
}

/// Limits of six runs an hour, each of twenty minutes.
fn limits() -> Limits {
    Limits {
        runs_per_hour: std::num::NonZeroU32::new(6).expect("six"),
        run_length: std::time::Duration::from_mins(20),
    }
}

#[tokio::test]
async fn a_question_starts_a_run_with_the_question() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let daemon = serve_subscription(&socket, vec![question_frame()]);
    let runner = Arc::new(RecordingRunner::default());

    wake_loop(
        &socket,
        ControlToken::new("token-alpha".to_owned()),
        limits(),
        Arc::clone(&runner),
    )
    .await
    .expect("the loop ends when the daemon closes the connection");
    daemon.await.expect("the fake daemon ends");

    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::Question]]);
}

#[tokio::test]
async fn an_event_that_wakes_nobody_starts_no_run() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let daemon = serve_subscription(&socket, vec![team_started_frame()]);
    let runner = Arc::new(RecordingRunner::default());

    wake_loop(
        &socket,
        ControlToken::new("token-alpha".to_owned()),
        limits(),
        Arc::clone(&runner),
    )
    .await
    .expect("the loop ends when the daemon closes the connection");
    daemon.await.expect("the fake daemon ends");

    assert!(runner.runs.lock().expect("the runs lock").is_empty());
}

/// A question frame, as the daemon sends it when a questions file is opened.
fn question_frame() -> Frame {
    let team = "team-20261226-223629-74zz".parse().expect("a team id");
    let task = "task-20261226-223629-1t4c".parse().expect("a task id");
    let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
    let kind = EventKind::QuestionAsked {
        team,
        task,
        number: std::num::NonZeroU32::MIN,
    };
    Frame::Event(Event::new(at, kind))
}

/// A notifier that counts the notices it is asked to send.
#[derive(Default)]
struct CountingNotifier {
    /// The number of notices sent.
    sent: std::sync::Mutex<usize>,
}

impl super::run::Notify for CountingNotifier {
    fn notify(
        &self,
        _title: &str,
        _text: &str,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        *self.sent.lock().expect("the notices lock") += 1;
        std::future::ready(Ok(std::process::ExitCode::SUCCESS))
    }
}

/// The sources of a loop whose daemon does not listen: the socket of `dir` is not there.
fn sources_without_daemon(dir: &Path) -> super::run::Sources {
    super::run::Sources {
        socket: dir.join("supervisor.sock"),
        token: ControlToken::new("token-alpha".to_owned()),
        token_dir: None,
        notifications: dir.join("notifications"),
    }
}

/// A round of the team that was merged.
fn merged_frame() -> Frame {
    let team = "team-20261226-223629-74zz".parse().expect("a team id");
    let round = "round-20261226-223629-74zz".parse().expect("a round id");
    let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
    Frame::Event(Event::new(
        at,
        EventKind::RoundClosed {
            team,
            round,
            item: None,
            how: agent_core::state::RoundEnd::Merged,
        },
    ))
}

#[tokio::test]
async fn a_merged_round_wakes_the_supervisor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let daemon = serve_subscription(&socket, vec![merged_frame()]);
    let runner = Arc::new(RecordingRunner::default());

    wake_loop(
        &socket,
        ControlToken::new("token-alpha".to_owned()),
        limits(),
        Arc::clone(&runner),
    )
    .await
    .expect("the loop ends when the daemon closes the connection");
    daemon.await.expect("the fake daemon ends");

    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::Merge]]);
}

/// A host helper whose daemon never answers, counting status, restart and notify calls.
#[derive(Default)]
struct SilentDaemonHost {
    /// How many times the loop asked the host helper for the daemon's status.
    status_calls: AtomicUsize,
    /// How many times the loop asked the host helper to restart the daemon.
    restarts: AtomicUsize,
    /// The notices the loop sent to the human.
    notices: std::sync::Mutex<Vec<(String, String)>>,
    /// Each call's kind and virtual time, oldest first.
    events: std::sync::Mutex<Vec<(&'static str, tokio::time::Instant)>>,
}

impl SilentDaemonHost {
    /// The virtual times at which calls of `kind` were made.
    fn times_of(&self, kind: &str) -> Vec<tokio::time::Instant> {
        self.events
            .lock()
            .expect("the events lock")
            .iter()
            .filter(|(seen, _)| *seen == kind)
            .map(|(_, at)| *at)
            .collect()
    }
}

impl super::run::Host for SilentDaemonHost {
    fn supervisor_name(&self) -> Option<&str> {
        Some("alpha")
    }

    fn notify(
        &self,
        title: &str,
        text: &str,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        self.events
            .lock()
            .expect("the events lock")
            .push(("notify", tokio::time::Instant::now()));
        self.notices
            .lock()
            .expect("the notices lock")
            .push((title.to_owned(), text.to_owned()));
        std::future::ready(Ok(std::process::ExitCode::SUCCESS))
    }

    fn status(
        &self,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        self.events
            .lock()
            .expect("the events lock")
            .push(("status", tokio::time::Instant::now()));
        self.status_calls.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(std::process::ExitCode::FAILURE))
    }

    fn restart(
        &self,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        self.events
            .lock()
            .expect("the events lock")
            .push(("restart", tokio::time::Instant::now()));
        self.restarts.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(std::process::ExitCode::SUCCESS))
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_daemon_is_revived_with_revive() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = Arc::new(SilentDaemonHost::default());
    let runner = Arc::new(RecordingRunner::default());
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        runner,
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is dead");
    };
    assert_eq!(host.status_calls.load(Ordering::SeqCst), 2);
    assert_eq!(host.restarts.load(Ordering::SeqCst), 1);
    let status_times = host.times_of("status");
    assert_eq!(status_times.len(), 2);
    assert_eq!(
        status_times[1].duration_since(status_times[0]),
        std::time::Duration::from_mins(2)
    );
    let restart_times = host.times_of("restart");
    assert_eq!(restart_times.len(), 1);
    assert!(
        restart_times[0].duration_since(status_times[0]) >= std::time::Duration::from_mins(2),
        "the restart must wait for the grace"
    );
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "supervisor alpha: daemon silent");
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes; the supervisor restarted it through the host helper."
    );
}

#[tokio::test(start_paused = true)]
async fn without_revive_the_human_is_only_told() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = Arc::new(SilentDaemonHost::default());
    let runner = Arc::new(RecordingRunner::default());
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        runner,
        Arc::clone(&host),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is dead");
    };
    assert_eq!(host.status_calls.load(Ordering::SeqCst), 2);
    assert_eq!(host.restarts.load(Ordering::SeqCst), 0);
    let status_times = host.times_of("status");
    assert_eq!(status_times.len(), 2);
    assert_eq!(
        status_times[1].duration_since(status_times[0]),
        std::time::Duration::from_mins(2)
    );
    let notice_times = host.times_of("notify");
    assert_eq!(notice_times.len(), 1);
    assert!(
        notice_times[0].duration_since(status_times[0]) >= std::time::Duration::from_mins(2),
        "the notice must wait for the grace"
    );
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "supervisor alpha: daemon silent");
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes and the supervisor has no `revive` permission to restart it."
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_restart_tells_the_human_it_failed() {
    for use_error in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let host = ScriptedDaemonHost {
            name: Some("alpha"),
            ..Default::default()
        };
        let result = if use_error {
            Err(crate::commands::hostctl::HostctlError::Output(std::io::Error::other(
                "hostctl is down",
            )))
        } else {
            Ok(std::process::ExitCode::FAILURE)
        };
        host.restarts.lock().expect("the restarts lock").push_back(result);
        let host = Arc::new(host);
        let looping = super::run::supervise_with_host(
            sources_without_daemon(dir.path()),
            limits(),
            None,
            Arc::new(RecordingRunner::default()),
            Arc::clone(&host),
            super::run::Revive::Allowed,
        );

        let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

        let Err(_still_looping) = outcome else {
            panic!("the loop goes on while the daemon is dead");
        };
        assert_eq!(host.calls_of("restart"), 1);
        let notices = host.notices.lock().expect("the notices lock");
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "supervisor alpha: daemon silent");
        assert_eq!(
            notices[0].1,
            "The daemon did not answer for two more minutes; the supervisor asked the host helper to restart it, and the request did not succeed."
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_daemon_that_answers_during_the_grace_is_not_restarted_or_announced() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    {
        let mut statuses = host.statuses.lock().expect("the statuses lock");
        statuses.push_back(Ok(std::process::ExitCode::FAILURE));
        statuses.push_back(Ok(std::process::ExitCode::SUCCESS));
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon stays open");
    };
    assert_eq!(host.calls_of("status"), 2);
    assert_eq!(host.calls_of("restart"), 0);
    assert!(host.notices.lock().expect("the notices lock").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_busy_host_helper_then_a_silent_daemon_still_revives() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    {
        let mut statuses = host.statuses.lock().expect("the statuses lock");
        statuses.push_back(Ok(std::process::ExitCode::from(75)));
        statuses.push_back(Ok(std::process::ExitCode::FAILURE));
        statuses.push_back(Ok(std::process::ExitCode::FAILURE));
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(6), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is dead");
    };
    assert_eq!(host.calls_of("status"), 3);
    assert_eq!(host.calls_of("restart"), 1);
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes; the supervisor restarted it through the host helper."
    );
}

/// A scripted host helper: each call takes the next scripted result or the default, and records what it did.
#[derive(Default)]
struct ScriptedDaemonHost {
    /// The supervisor's name when the host reports one.
    name: Option<&'static str>,
    /// Scripted status results, popped oldest first; the default is a silent daemon.
    statuses: std::sync::Mutex<
        std::collections::VecDeque<Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>>,
    >,
    /// Scripted restart results, popped oldest first; the default is success.
    restarts: std::sync::Mutex<
        std::collections::VecDeque<Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>>,
    >,
    /// Scripted notify results, popped oldest first; the default is success.
    notifies: std::sync::Mutex<
        std::collections::VecDeque<Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>>,
    >,
    /// Each call's kind and virtual time, oldest first.
    calls: std::sync::Mutex<Vec<(&'static str, tokio::time::Instant)>>,
    /// The notices that were filed successfully.
    notices: std::sync::Mutex<Vec<(String, String)>>,
}

impl ScriptedDaemonHost {
    /// Records one call of `kind` and returns the next scripted result or `default`.
    fn next(
        &self,
        kind: &'static str,
        queue: &std::sync::Mutex<
            std::collections::VecDeque<Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>>,
        >,
        default: std::process::ExitCode,
    ) -> Result<std::process::ExitCode, crate::commands::hostctl::HostctlError> {
        self.calls
            .lock()
            .expect("the calls lock")
            .push((kind, tokio::time::Instant::now()));
        queue.lock().expect("the queue lock").pop_front().unwrap_or(Ok(default))
    }

    /// How many calls of `kind` were made.
    fn calls_of(&self, kind: &str) -> usize {
        self.calls
            .lock()
            .expect("the calls lock")
            .iter()
            .filter(|(seen, _)| *seen == kind)
            .count()
    }
}

impl super::run::Host for ScriptedDaemonHost {
    fn supervisor_name(&self) -> Option<&str> {
        self.name
    }

    fn notify(
        &self,
        title: &str,
        text: &str,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        let result = self.next("notify", &self.notifies, std::process::ExitCode::SUCCESS);
        if matches!(&result, Ok(code) if *code == std::process::ExitCode::SUCCESS) {
            self.notices
                .lock()
                .expect("the notices lock")
                .push((title.to_owned(), text.to_owned()));
        }
        std::future::ready(result)
    }

    fn status(
        &self,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        std::future::ready(self.next("status", &self.statuses, std::process::ExitCode::FAILURE))
    }

    fn restart(
        &self,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        std::future::ready(self.next("restart", &self.restarts, std::process::ExitCode::SUCCESS))
    }
}

#[tokio::test(start_paused = true)]
async fn the_revive_notice_names_the_supervisor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is dead");
    };
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "supervisor alpha: daemon silent");
}

#[tokio::test]
async fn the_revive_restart_names_the_supervisor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("hostctl.sock");
    let listener = UnixListener::bind(&socket).expect("bind fake hostctl");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("request line");
        let request: agent_core::hostctl::HostRequest = serde_json::from_str(&line).expect("request");
        let reply = agent_core::hostctl::HostReply {
            outcome: agent_core::hostctl::HostOutcome::Done,
            text: "restarted".to_owned(),
        };
        let encoded = format!("{}\n", serde_json::to_string(&reply).expect("encode reply"));
        write.write_all(encoded.as_bytes()).await.expect("write reply");
        request
    });
    let host = super::run::HostClient::new(socket, 240, "alpha".to_owned());

    let code = super::run::Host::restart(&host).await.expect("restart answer");

    assert_eq!(code, std::process::ExitCode::SUCCESS);
    let request = server.await.expect("the fake hostctl ends");
    assert_eq!(
        request,
        agent_core::hostctl::HostRequest::Restart {
            mode: agent_core::hostctl::RestartMode::Wait,
            from: "supervisor alpha".to_owned(),
        }
    );
}

/// `hostctl status` exits 0 with the busy text for a daemon that is alive but busy; the watch must not restart it.
#[tokio::test(start_paused = true)]
async fn the_watch_never_restarts_a_busy_daemon() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    for _ in 0..10 {
        host.statuses
            .lock()
            .expect("the statuses lock")
            .push_back(Ok(std::process::ExitCode::SUCCESS));
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is busy");
    };
    assert_eq!(host.calls_of("status"), 1);
    assert_eq!(host.calls_of("restart"), 0);
    assert!(host.notices.lock().expect("the notices lock").is_empty());
}

/// A daemon that is really gone still makes the watch revive it when `revive` is allowed.
#[tokio::test(start_paused = true)]
async fn the_watch_still_revives_a_gone_daemon() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    for _ in 0..2 {
        host.statuses
            .lock()
            .expect("the statuses lock")
            .push_back(Ok(std::process::ExitCode::FAILURE));
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is gone");
    };
    assert_eq!(host.calls_of("status"), 2);
    assert_eq!(host.calls_of("restart"), 1);
    assert_eq!(host.notices.lock().expect("the notices lock").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_busy_host_helper_is_not_taken_for_a_dead_daemon() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    for _ in 0..20 {
        host.statuses
            .lock()
            .expect("the statuses lock")
            .push_back(Ok(std::process::ExitCode::from(75)));
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the host helper is busy");
    };
    assert_eq!(host.calls_of("restart"), 0);
    assert!(host.notices.lock().expect("the notices lock").is_empty());
    assert!(host.calls_of("status") >= 2, "the busy helper must be asked again");
}

#[tokio::test(start_paused = true)]
async fn a_model_failure_during_the_grace_does_not_cancel_revive() {
    struct FailingAfter {
        delay: std::time::Duration,
    }
    impl ModelRun for FailingAfter {
        async fn run(&self, _events: Vec<WakeEvent>) -> Result<(), RunFailure> {
            tokio::time::sleep(self.delay).await;
            Err(RunFailure::NotImplemented)
        }
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(FailingAfter {
            delay: std::time::Duration::from_mins(1),
        }),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(6), looping).await;

    let Ok(Err(super::run::LoopError::Run(RunFailure::NotImplemented))) = outcome else {
        panic!("the model failure ends the loop after the revive watch finishes");
    };
    assert_eq!(host.calls_of("restart"), 1);
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes; the supervisor restarted it through the host helper."
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_outage_notice_is_retried() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    host.notifies
        .lock()
        .expect("the notifies lock")
        .push_back(Ok(std::process::ExitCode::from(75)));
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(5), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on after the notice is delivered");
    };
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes and the supervisor has no `revive` permission to restart it."
    );
    assert_eq!(host.calls_of("notify"), 2);
}

#[tokio::test(start_paused = true)]
async fn an_outage_notice_refused_for_longer_than_the_first_retries_is_still_delivered() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    {
        let mut notifies = host.notifies.lock().expect("the notifies lock");
        for _ in 0..10 {
            notifies.push_back(Ok(std::process::ExitCode::from(75)));
        }
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(120), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on after the notice is delivered");
    };
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "supervisor alpha: daemon silent");
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes and the supervisor has no `revive` permission to restart it."
    );
    assert_eq!(host.calls_of("notify"), 11);
}

#[tokio::test(start_paused = true)]
async fn a_busy_host_helper_that_answers_later_still_revives_the_daemon() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    for _ in 0..10 {
        host.statuses
            .lock()
            .expect("the statuses lock")
            .push_back(Ok(std::process::ExitCode::from(75)));
    }
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(20), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is dead");
    };
    assert_eq!(host.calls_of("status"), 12);
    assert_eq!(host.calls_of("restart"), 1);
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes; the supervisor restarted it through the host helper."
    );
}

/// How a [`StuckHost`] answers status probes.
#[derive(Clone, Copy)]
enum StuckStatus {
    /// The host helper cannot be run.
    Unavailable,
    /// The host helper is busy and refuses the request for now.
    Busy,
    /// The host helper reports that the daemon does not answer.
    Silent,
}

/// A host whose status or notices never become available, for shutdown tests.
struct StuckHost {
    /// How the host answers status probes.
    status: StuckStatus,
    /// Whether every notice is refused with exit 75.
    refuse_notices: bool,
    /// How many status probes were made.
    status_calls: AtomicUsize,
    /// How many notices were attempted.
    notify_calls: AtomicUsize,
}

impl super::run::Host for StuckHost {
    fn notify(
        &self,
        _title: &str,
        _text: &str,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        self.notify_calls.fetch_add(1, Ordering::SeqCst);
        let code = if self.refuse_notices {
            std::process::ExitCode::from(75)
        } else {
            std::process::ExitCode::SUCCESS
        };
        std::future::ready(Ok(code))
    }

    fn status(
        &self,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        self.status_calls.fetch_add(1, Ordering::SeqCst);
        match self.status {
            StuckStatus::Unavailable => std::future::ready(Err(crate::commands::hostctl::HostctlError::Output(
                std::io::Error::other("hostctl is down"),
            ))),
            StuckStatus::Busy => std::future::ready(Ok(std::process::ExitCode::from(75))),
            StuckStatus::Silent => std::future::ready(Ok(std::process::ExitCode::FAILURE)),
        }
    }

    fn restart(
        &self,
    ) -> impl Future<Output = Result<std::process::ExitCode, crate::commands::hostctl::HostctlError>> + Send {
        std::future::ready(Ok(std::process::ExitCode::SUCCESS))
    }
}

/// A model run that fails after `delay`.
struct FailsAfter {
    /// How long the run takes before it fails.
    delay: std::time::Duration,
}

impl ModelRun for FailsAfter {
    async fn run(&self, _events: Vec<WakeEvent>) -> Result<(), RunFailure> {
        tokio::time::sleep(self.delay).await;
        Err(RunFailure::NotImplemented)
    }
}

#[tokio::test(start_paused = true)]
async fn a_model_failure_does_not_hang_shutdown_when_status_stays_stuck() {
    for status in [StuckStatus::Unavailable, StuckStatus::Busy] {
        let dir = tempfile::tempdir().expect("temp dir");
        let host = Arc::new(StuckHost {
            status,
            refuse_notices: false,
            status_calls: AtomicUsize::new(0),
            notify_calls: AtomicUsize::new(0),
        });
        let looping = super::run::supervise_with_host(
            sources_without_daemon(dir.path()),
            limits(),
            None,
            Arc::new(FailsAfter {
                delay: std::time::Duration::from_mins(1),
            }),
            Arc::clone(&host),
            super::run::Revive::Allowed,
        );

        let outcome = tokio::time::timeout(std::time::Duration::from_mins(10), looping).await;

        let Ok(Err(super::run::LoopError::Run(RunFailure::NotImplemented))) = outcome else {
            panic!("the model failure must end the loop even while status stays stuck");
        };
        assert!(host.status_calls.load(Ordering::SeqCst) >= 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_model_failure_does_not_hang_shutdown_when_notices_stay_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = Arc::new(StuckHost {
        status: StuckStatus::Silent,
        refuse_notices: true,
        status_calls: AtomicUsize::new(0),
        notify_calls: AtomicUsize::new(0),
    });
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(FailsAfter {
            delay: std::time::Duration::from_mins(3),
        }),
        Arc::clone(&host),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(10), looping).await;

    let Ok(Err(super::run::LoopError::Run(RunFailure::NotImplemented))) = outcome else {
        panic!("the model failure must end the loop even while notices stay refused");
    };
    assert!(host.notify_calls.load(Ordering::SeqCst) >= 2);
}

#[tokio::test(start_paused = true)]
async fn review_cancelling_shutdown_must_stop_the_dead_watch() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = Arc::new(SilentDaemonHost::default());
    let mut looping = Box::pin(super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(FailsAfter {
            delay: std::time::Duration::from_secs(30),
        }),
        Arc::clone(&host),
        super::run::Revive::Allowed,
    ));

    tokio::select! {
        outcome = &mut looping => panic!("the loop ended before shutdown was cancelled: {outcome:?}"),
        () = tokio::time::sleep(std::time::Duration::from_mins(3)) => {}
    }
    drop(looping);

    tokio::time::sleep(std::time::Duration::from_mins(5)).await;
    assert_eq!(host.restarts.load(Ordering::SeqCst), 0);
    assert!(host.notices.lock().expect("the notices lock").is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_outage_notice_retries_when_the_host_helper_cannot_run() {
    let dir = tempfile::tempdir().expect("temp dir");
    let host = ScriptedDaemonHost {
        name: Some("alpha"),
        ..Default::default()
    };
    host.notifies
        .lock()
        .expect("the notifies lock")
        .push_back(Err(crate::commands::hostctl::HostctlError::Output(
            std::io::Error::other("hostctl is down"),
        )));
    let host = Arc::new(host);
    let looping = super::run::supervise_with_host(
        sources_without_daemon(dir.path()),
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::clone(&host),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(10), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on after the notice is delivered");
    };
    let notices = host.notices.lock().expect("the notices lock");
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].1,
        "The daemon did not answer for two more minutes and the supervisor has no `revive` permission to restart it."
    );
    assert_eq!(host.calls_of("notify"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_silent_daemon_wakes_the_supervisor_after_two_minutes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runner = Arc::new(RecordingRunner::default());
    let notifier = Arc::new(CountingNotifier::default());
    let looping = super::run::supervise(
        sources_without_daemon(dir.path()),
        limits(),
        Arc::clone(&runner),
        notifier,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(3), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon is silent");
    };
    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::DaemonSilent]]);
}

#[tokio::test(start_paused = true)]
async fn a_held_back_queue_tells_the_human_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runner = Arc::new(RecordingRunner::default());
    let notifier = Arc::new(CountingNotifier::default());
    let one_run = Limits {
        runs_per_hour: std::num::NonZeroU32::new(1).expect("one"),
        run_length: std::time::Duration::from_mins(20),
    };
    let looping = super::run::supervise(
        sources_without_daemon(dir.path()),
        one_run,
        Arc::clone(&runner),
        Arc::clone(&notifier),
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(61), looping).await;

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on for the whole hour");
    };
    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::DaemonSilent]]);
    assert_eq!(*notifier.sent.lock().expect("the notices lock"), 1);
}

#[tokio::test]
async fn a_new_notification_file_is_seen_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut watch = super::run::NoticeWatch::start(dir.path().to_path_buf())
        .await
        .expect("the directory can be watched");
    std::fs::write(dir.path().join("notification-1.md"), "text").expect("write the notification");

    assert_eq!(watch.new_files().await.expect("a scan"), 1);
    assert_eq!(watch.new_files().await.expect("a scan"), 0);
}

#[tokio::test]
async fn the_command_stops_at_its_first_wake_up_while_the_model_run_is_not_built() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = dir.path().join("supervisor.sock");
    let daemon = serve_subscription(&sources.socket, vec![question_frame()]);

    let error = super::run::supervise(
        sources,
        limits(),
        Arc::new(super::run::NotImplementedRun),
        Arc::new(CountingNotifier::default()),
    )
    .await
    .expect_err("the first wake-up cannot run");
    daemon.await.expect("the fake daemon ends");

    assert!(matches!(error, super::run::LoopError::Run(RunFailure::NotImplemented)));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "container-mount fixture and full-sandbox assertions"
)]
fn container_equivalent_mounts_start_the_supervisor_without_secrets() {
    let unit_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/quadlet/team-agents-supervisor.container");
    let unit = std::fs::read_to_string(&unit_path).expect("read the supervisor quadlet");
    let volumes: Vec<&str> = unit.lines().filter(|line| line.starts_with("Volume=")).collect();
    assert!(
        volumes.contains(&"Volume=%h/agents-rs/agents.toml:%h/agents-rs/agents.toml:ro"),
        "the supervisor quadlet must mount agents.toml read-only; got {volumes:?}"
    );
    for forbidden in ["secrets.toml", "control.token", "agent.sock", "history.db"] {
        assert!(
            volumes.iter().all(|line| !line.contains(forbidden)),
            "the supervisor quadlet must not mount {forbidden}"
        );
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let home_root = dir.path().join("agents-rs");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(home_root.join("rules")).expect("rules dir");
    std::fs::create_dir_all(home_root.join("notifications")).expect("notifications dir");
    std::fs::create_dir_all(home_root.join("supervisors/alpha")).expect("supervisor dir");
    std::fs::create_dir_all(home_root.join("supervisor-socket")).expect("socket dir");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let claude_config = dir.path().join("claude-config");
    std::fs::create_dir_all(&claude_config).expect("claude config dir");

    let bin_dir = dir.path().join("bin");
    let prompts_dir = dir.path().join("prompts");
    let skills_dir = dir.path().join("skills");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(prompts_dir.join("supervisor")).expect("prompts dir");
    std::fs::write(
        prompts_dir.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");

    let rules_capture = dir.path().join("rules-capture.json");
    let cli_capture = dir.path().join("cli-capture.txt");
    let fake_cli = bin_dir.join("fake-claude");
    write_executable(
        &fake_cli,
        &format!(
            "#!/bin/sh\nset -eu\nprintf 'DIR=%s\\n' \"$AGENT_SUPERVISOR_DIR\" > {}\nexit 7\n",
            cli_capture.display()
        ),
    );
    let fake_agent = bin_dir.join("fake-agent");
    write_executable(
        &fake_agent,
        &format!(
            "#!/bin/sh\nset -eu\n[ \"$1\" = sandbox-exec ] || exit 2\nshift\nif [ \"$1\" = --cgroup ]; then shift 2; fi\n[ \"$1\" = --rules ] && [ \"$3\" = -- ] || exit 2\ncp \"$2\" {}\nshift 3\nexec \"$@\"\n",
            rules_capture.display()
        ),
    );

    let agents_toml = format!(
        "[binaries]\n\
         claude = {cli:?}\n\
         [agents.normal]\n\
         cli = \"codex\"\n\
         [investigators.inv]\n\
         cli = \"claude\"\n\
         [tiers]\n\
         normal = [\"normal\"]\n\
         [control]\n\
         require_token = true\n\
         [sandbox]\n\
         mode = \"full\"\n\
         [accounts.alpha]\n\
         owner = \"alpha\"\n\
         [accounts.alpha.env]\n\
         CLAUDE_CONFIG_DIR = {claude_config:?}\n\
         [supervisors.alpha]\n\
         cli = \"claude\"\n\
         account = \"alpha\"\n",
        cli = fake_cli.to_string_lossy().into_owned(),
        claude_config = claude_config.to_string_lossy().into_owned(),
    );
    std::fs::write(home_root.join("agents.toml"), agents_toml).expect("write agents.toml");
    std::fs::write(home_root.join("supervisors/alpha/token"), "token-alpha\n").expect("write token");

    let hostctl_path = state_dir.join("hostctl.toml");
    let hostctl_toml = format!(
        "socket = {sock:?}\nagents_home = {home:?}\nunits = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\nbuild = [\"true\"]\nnotify = [\"true\"]\n\
         wait_minutes = 240\nrestarts_per_hour = 4\nallow_force = false\n",
        sock = dir.path().join("hostctl.sock").to_string_lossy().into_owned(),
        home = home_root.to_string_lossy().into_owned(),
    );
    std::fs::write(&hostctl_path, hostctl_toml).expect("write hostctl.toml");

    let abs_home =
        agent_core::config::AbsolutePath::try_from(home_root.to_string_lossy().into_owned()).expect("absolute home");
    let home = agent_runtime::store::Home::new(&abs_home);
    let listener = std::os::unix::net::UnixListener::bind(home.supervisor_socket_file()).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader as StdBufReader, Write};
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut line = String::new();
        StdBufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let request: Request = serde_json::from_str(&line).expect("parse subscribe");
        assert_eq!(request.token, Some(ControlToken::new("token-alpha".to_owned())));
        let subscribed = Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] }));
        for frame in [subscribed, question_frame()] {
            let encoded = serde_json::to_string(&frame).expect("encode frame");
            writeln!(writer, "{encoded}").expect("write frame");
        }
    });

    let args = super::SuperviseArgs {
        name: "alpha".to_owned(),
        hostctl: hostctl_path,
        cgroup_base: Some(fake_cgroup_base(dir.path())),
    };
    let error = super::execute_with_agent(&home, &prompts_dir, &args, fake_agent)
        .expect_err("fake CLI exits 7 after proving sandboxed execution");
    daemon.join().expect("fake daemon thread");

    assert!(
        matches!(
            error,
            super::SuperviseError::Loop(super::run::LoopError::Run(RunFailure::Model(
                super::model::ModelError::Exited(_)
            )))
        ),
        "expected sandboxed fake CLI exit after subscribing, got {error:?}"
    );
    let rules_text = std::fs::read_to_string(&rules_capture).expect("sandbox-exec rules written");
    let parsed = agent_runtime::sandbox::SandboxRules::parse(&rules_text).expect("valid rules");
    assert!(parsed.readable().is_some(), "supervisor run must use full sandbox mode");
    assert!(
        parsed
            .readable()
            .is_some_and(|readable| readable.iter().any(|p| p.as_path() == prompts_dir.as_path())),
        "prompts_dir must be readable"
    );
    assert!(
        parsed
            .readable()
            .is_some_and(|readable| readable.iter().any(|p| p.as_path() == skills_dir.as_path())),
        "the clone's skills directory must be readable"
    );
    let cli_out = std::fs::read_to_string(&cli_capture).expect("fake CLI must have run");
    assert!(
        cli_out.contains(&format!("DIR={}", home_root.join("supervisors/alpha").display())),
        "AGENT_SUPERVISOR_DIR must reach fake CLI: {cli_out:?}"
    );
}

/// The path of the `agent` executable built beside the test binary.
fn agent_binary() -> PathBuf {
    let this = std::env::current_exe()
        .expect("test executable path")
        .canonicalize()
        .expect("test executable canonical path");
    let profile = this
        .parent()
        .and_then(Path::parent)
        .expect("profile directory of the test executable");
    let agent = profile.join("agent");
    assert!(agent.is_file(), "the agent binary is missing at {}", agent.display());
    agent
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end Landlock process fixture and assertions"
)]
fn supervise_model_run_enforces_real_landlock_mounts_end_to_end() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home_root = dir.path().join("agents-rs");
    let state = dir.path().join("state");
    let outside = dir.path().join("outside");
    let prompts = dir.path().join("repo/prompts");
    let skills = dir.path().join("repo/skills");
    let bin_dir = dir.path().join("bin");
    let claude_config = dir.path().join("claude-config");
    for path in [
        home_root.join("rules"),
        home_root.join("notifications"),
        home_root.join("supervisors/alpha"),
        home_root.join("supervisor-socket"),
        home_root.join("supervision/documents"),
        state.clone(),
        outside.clone(),
        prompts.join("supervisor"),
        skills.join("team-agents-supervise"),
        bin_dir.clone(),
        claude_config.clone(),
    ] {
        std::fs::create_dir_all(&path).expect("create dir");
    }
    let cg_base = fake_cgroup_base(dir.path());
    std::fs::write(outside.join("secret.txt"), "forbidden-secret\n").expect("write secret");
    std::fs::write(skills.join("team-agents-supervise/SKILL.md"), "# Supervise\n").expect("write skill");
    std::fs::write(home_root.join("supervisors/alpha/token"), "token-alpha\n").expect("write token");
    std::fs::write(
        prompts.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");

    let report = state.join("work/report.txt");
    let fake_cli = bin_dir.join("fake-claude");
    write_executable(
        &fake_cli,
        &format!(
            "#!/bin/sh\n\
             set -eu\n\
             if cat {outside:?} >/dev/null 2>&1; then\n\
               printf 'OUTSIDE=READ\\n' > {report:?}\n\
             else\n\
               printf 'OUTSIDE=DENIED\\n' > {report:?}\n\
             fi\n\
             printf 'SKILL=%s\\n' \"$(cat .claude/skills/team-agents-supervise/SKILL.md)\" >> {report:?}\n\
             printf 'AGENT_SKILL=%s\\n' \"$(cat .agents/skills/team-agents-supervise/SKILL.md)\" >> {report:?}\n\
             printf 'DIR=%s\\n' \"$AGENT_SUPERVISOR_DIR\" >> {report:?}\n\
             exit 9\n",
            outside = outside.join("secret.txt"),
            report = report,
        ),
    );

    let agents_toml = format!(
        "[binaries]\n\
         claude = {cli:?}\n\
         [agents.normal]\n\
         cli = \"codex\"\n\
         [investigators.inv]\n\
         cli = \"claude\"\n\
         [tiers]\n\
         normal = [\"normal\"]\n\
         [control]\n\
         require_token = true\n\
         [sandbox]\n\
         mode = \"full\"\n\
         [accounts.alpha]\n\
         owner = \"alpha\"\n\
         [accounts.alpha.env]\n\
         CLAUDE_CONFIG_DIR = {claude_config:?}\n\
         [supervisors.alpha]\n\
         cli = \"claude\"\n\
         account = \"alpha\"\n",
        cli = fake_cli.to_string_lossy().into_owned(),
        claude_config = claude_config.to_string_lossy().into_owned(),
    );
    std::fs::write(home_root.join("agents.toml"), agents_toml).expect("write agents.toml");

    let hostctl_path = state.join("hostctl.toml");
    let hostctl_toml = format!(
        "socket = {sock:?}\nagents_home = {home:?}\nunits = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\nbuild = [\"true\"]\nnotify = [\"true\"]\n\
         wait_minutes = 240\nrestarts_per_hour = 4\nallow_force = false\n",
        sock = dir.path().join("hostctl.sock").to_string_lossy().into_owned(),
        home = home_root.to_string_lossy().into_owned(),
    );
    std::fs::write(&hostctl_path, hostctl_toml).expect("write hostctl.toml");

    let abs_home =
        agent_core::config::AbsolutePath::try_from(home_root.to_string_lossy().into_owned()).expect("absolute home");
    let home = agent_runtime::store::Home::new(&abs_home);
    let listener = std::os::unix::net::UnixListener::bind(home.supervisor_socket_file()).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader as StdBufReader, Write};
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone");
        let mut line = String::new();
        StdBufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let req: Request = serde_json::from_str(&line).expect("parse subscribe");
        assert_eq!(req.token, Some(ControlToken::new("token-alpha".to_owned())));
        let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("ts");
        let q = Frame::Event(Event::new(
            at,
            EventKind::QuestionAsked {
                team: "team-20261226-223629-74zz".parse().expect("team"),
                task: "task-20261226-223629-1t4c".parse().expect("task"),
                number: std::num::NonZeroU32::MIN,
            },
        ));
        for frame in [
            Frame::Response(Response::ok(req.id, Reply::Subscribed { teams: vec![] })),
            q,
        ] {
            writeln!(writer, "{}", serde_json::to_string(&frame).expect("encode")).expect("write");
        }
    });

    let real_agent = agent_binary();
    let wrapper_agent = bin_dir.join("fake-agent");
    write_executable(
        &wrapper_agent,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nprev=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"--cgroup\" ]; then cg=\"$arg\"; fi\n  prev=\"$arg\"\ndone\nif [ -n \"$cg\" ]; then : > \"$cg/cgroup.procs\"; fi\nexec \"{}\" \"$@\"\n",
            real_agent.display()
        ),
    );
    let args = super::SuperviseArgs {
        name: "alpha".to_owned(),
        hostctl: hostctl_path,
        cgroup_base: Some(cg_base),
    };
    let error = super::execute_with_agent(&home, &prompts, &args, wrapper_agent)
        .expect_err("fake CLI exits 9 so supervise stops");
    daemon.join().expect("daemon thread");

    assert!(
        matches!(
            error,
            super::SuperviseError::Loop(super::run::LoopError::Run(super::run::RunFailure::Model(
                super::model::ModelError::Exited(_)
            )))
        ),
        "expected sandboxed fake CLI exit, got {error:?}"
    );
    if matches!(
        agent_runtime::sandbox::probe_kernel(),
        agent_runtime::sandbox::KernelSupport::Landlock(_)
    ) {
        let body = std::fs::read_to_string(&report)
            .unwrap_or_else(|e| panic!("fake CLI wrote report ({e}); error: {error:?}"));
        assert!(
            body.contains("OUTSIDE=DENIED"),
            "Landlock must deny outside read: {body:?}"
        );
        assert!(
            body.contains("SKILL=# Supervise"),
            "claude skills link must work: {body:?}"
        );
        assert!(
            body.contains("AGENT_SKILL=# Supervise"),
            "agents skills link must work: {body:?}"
        );
        assert!(
            body.contains(&format!("DIR={}", home_root.join("supervisors/alpha").display())),
            "AGENT_SUPERVISOR_DIR must be set: {body:?}"
        );
    }
}

#[tokio::test]
async fn an_item_marked_done_wakes_the_supervisor_as_a_merge() {
    use agent_core::status::ItemStatus;

    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
    let make_item = |status| {
        Frame::Event(Event::new(
            at,
            EventKind::ItemStatus {
                team: "team-20261226-223629-74zz".parse().expect("team id"),
                item: "1.1".parse().expect("item id"),
                round: "round-20261226-223629-aaaa".parse().expect("round id"),
                status,
            },
        ))
    };
    let daemon = serve_subscription(
        &socket,
        vec![make_item(ItemStatus::InReview), make_item(ItemStatus::Done)],
    );
    let runner = Arc::new(RecordingRunner::default());

    wake_loop(
        &socket,
        ControlToken::new("token-alpha".to_owned()),
        limits(),
        Arc::clone(&runner),
    )
    .await
    .expect("the loop ends when the daemon closes the connection");
    daemon.await.expect("the fake daemon ends");

    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::Merge]]);
}

#[tokio::test(start_paused = true)]
async fn events_during_a_pending_run_are_batched_into_the_next_run() {
    struct SlowRunner {
        runs: std::sync::Mutex<Vec<Vec<WakeEvent>>>,
    }
    impl ModelRun for SlowRunner {
        async fn run(&self, events: Vec<WakeEvent>) -> Result<(), RunFailure> {
            self.runs.lock().expect("the runs lock").push(events);
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok(())
        }
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&sources.socket).expect("bind socket");
    let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("a timestamp");
    let merge = Frame::Event(Event::new(
        at,
        EventKind::RoundClosed {
            team: "team-20261226-223629-74zz".parse().expect("team id"),
            item: None,
            round: "round-20261226-223629-aaaa".parse().expect("round id"),
            how: agent_core::state::RoundEnd::Merged,
        },
    ));
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("subscribe line");
        let request: Request = serde_json::from_str(&line).expect("request");
        send_frame(
            &mut write,
            &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
        )
        .await;
        for frame in [question_frame(), merge, question_frame()] {
            send_frame(&mut write, &frame).await;
        }
        std::future::pending::<()>().await;
    });

    let runner = Arc::new(SlowRunner {
        runs: std::sync::Mutex::new(Vec::new()),
    });
    let looping = super::run::supervise(
        sources,
        limits(),
        Arc::clone(&runner),
        Arc::new(CountingNotifier::default()),
    );
    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(150), looping).await else {
        panic!("the loop goes on while the fake daemon stays open");
    };
    daemon.abort();

    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(
        runs,
        vec![vec![WakeEvent::Question], vec![WakeEvent::Merge, WakeEvent::Question]]
    );
}

#[tokio::test(start_paused = true)]
async fn an_unresponsive_subscribe_wakes_the_supervisor_as_daemon_silent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&sources.socket).expect("bind socket");
    let daemon = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let runner = Arc::new(RecordingRunner::default());
    let looping = super::run::supervise(
        sources,
        limits(),
        Arc::clone(&runner),
        Arc::new(CountingNotifier::default()),
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(3), looping).await;
    daemon.abort();

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon ignores subscribe");
    };
    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::DaemonSilent]]);
}

#[tokio::test(start_paused = true)]
async fn a_silent_daemon_after_subscribe_wakes_the_supervisor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&sources.socket).expect("bind socket");
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("subscribe line");
        let request: Request = serde_json::from_str(&line).expect("request");
        send_frame(
            &mut write,
            &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
        )
        .await;
        let mut held = Vec::new();
        while let Ok((conn, _)) = listener.accept().await {
            held.push(conn);
        }
    });
    let runner = Arc::new(RecordingRunner::default());
    let looping = super::run::supervise(
        sources,
        limits(),
        Arc::clone(&runner),
        Arc::new(CountingNotifier::default()),
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(3), looping).await;
    daemon.abort();

    let Err(_still_looping) = outcome else {
        panic!("the loop goes on while the daemon stays silent after subscribe");
    };
    let runs = runner.runs.lock().expect("the runs lock").clone();
    assert_eq!(runs, vec![vec![WakeEvent::DaemonSilent]]);
}

#[tokio::test]
async fn cancelling_supervise_shuts_down_the_reader_task() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&sources.socket).expect("bind socket");
    let (subscribed_tx, subscribed_rx) = tokio::sync::oneshot::channel();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let line = lines.next_line().await.expect("read").expect("subscribe line");
        let request: Request = serde_json::from_str(&line).expect("request");
        send_frame(
            &mut write,
            &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
        )
        .await;
        subscribed_tx.send(()).expect("signal subscribed");
        let next = lines.next_line().await;
        assert!(
            matches!(next, Ok(None)) || matches!(&next, Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset),
            "expected peer close after reader shutdown, got {next:?}"
        );
        closed_tx.send(()).expect("signal closed");
    });

    let mut looping = Box::pin(super::run::supervise(
        sources,
        limits(),
        Arc::new(RecordingRunner::default()),
        Arc::new(CountingNotifier::default()),
    ));
    tokio::select! {
        res = &mut looping => panic!("supervise ended unexpectedly: {res:?}"),
        ready = subscribed_rx => ready.expect("daemon subscribed"),
    }
    drop(looping);

    tokio::time::timeout(std::time::Duration::from_secs(2), closed_rx)
        .await
        .expect("reader task must close the socket when supervise is cancelled")
        .expect("daemon observed EOF");
    daemon.await.expect("fake daemon ends");
}

#[tokio::test]
async fn a_panicking_reader_task_surfaces_reader_join_error() {
    let reader = tokio::spawn(async {
        panic!("simulated reader panic");
    });
    let error = super::run::join_reader(reader)
        .await
        .expect_err("a panicking reader must return an error");
    assert!(matches!(error, super::run::LoopError::ReaderJoin(_)), "{error:?}");
}

#[tokio::test]
async fn read_token_accepts_4096_bytes_and_refuses_4097_bytes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let exact = "a".repeat(4096);
    std::fs::write(dir.path().join("token"), &exact).expect("write 4096-byte token");
    let token = read_token(dir.path()).await.expect("4096-byte token is accepted");
    assert_eq!(token, ControlToken::new(exact));

    let too_long = "a".repeat(4097);
    let path = dir.path().join("token");
    std::fs::write(&path, &too_long).expect("write 4097-byte token");
    let error = read_token(dir.path())
        .await
        .expect_err("4097-byte token must be refused");
    assert!(
        matches!(&error, LinkError::Token(p, _) if *p == path),
        "expected LinkError::Token for {path:?}, got {error:?}"
    );
}

#[tokio::test]
async fn subscribe_reports_decode_refused_unexpected_and_closed_replies() {
    use agent_core::protocol::{Failure, FailureKind};

    async fn run_reply(reply_line: Option<String>) -> LinkError {
        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("supervisor.sock");
        let listener = UnixListener::bind(&socket).expect("bind socket");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read, mut write) = stream.into_split();
            let _line = BufReader::new(read)
                .lines()
                .next_line()
                .await
                .expect("read request")
                .expect("request line");
            if let Some(line) = reply_line {
                write.write_all(line.as_bytes()).await.expect("write reply");
            }
        });
        let error = SupervisorLink::open(&socket, ControlToken::new("token-alpha".to_owned()))
            .await
            .err()
            .expect("subscribe must fail");
        server.await.expect("server ends");
        error
    }

    let decode_err = run_reply(Some("not-json\n".to_owned())).await;
    assert!(matches!(decode_err, LinkError::Decode(_)), "{decode_err:?}");

    let refused = Frame::Response(Response::error(
        agent_core::protocol::RequestId(1),
        Failure {
            kind: FailureKind::NotFound,
            message: "denied".to_owned(),
        },
    ));
    let refused_line = format!("{}\n", serde_json::to_string(&refused).expect("encode"));
    let refused_err = run_reply(Some(refused_line)).await;
    assert!(matches!(refused_err, LinkError::Refused(_)), "{refused_err:?}");

    let unexpected = Frame::Response(Response::ok(
        agent_core::protocol::RequestId(1),
        Reply::Teams { teams: vec![] },
    ));
    let unexpected_line = format!("{}\n", serde_json::to_string(&unexpected).expect("encode"));
    let unexpected_err = run_reply(Some(unexpected_line)).await;
    assert!(matches!(unexpected_err, LinkError::Refused(_)), "{unexpected_err:?}");

    let closed_err = run_reply(None).await;
    assert!(matches!(closed_err, LinkError::Closed), "{closed_err:?}");
}

#[tokio::test(start_paused = true)]
async fn a_limit_notice_after_a_run_is_not_cancelled_by_a_timer_tick() {
    struct ShortRunner;
    impl ModelRun for ShortRunner {
        async fn run(&self, _events: Vec<WakeEvent>) -> Result<(), RunFailure> {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            Ok(())
        }
    }
    #[derive(Default)]
    struct SlowNotifier {
        sent: std::sync::Mutex<u32>,
    }
    impl super::run::Notify for SlowNotifier {
        async fn notify(
            &self,
            _title: &str,
            _text: &str,
        ) -> Result<std::process::ExitCode, crate::hostctl::HostctlError> {
            tokio::time::sleep(std::time::Duration::from_secs(40)).await;
            *self.sent.lock().expect("the notices lock") += 1;
            Ok(std::process::ExitCode::SUCCESS)
        }
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&sources.socket).expect("bind socket");
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("subscribe line");
        let request: Request = serde_json::from_str(&line).expect("request");
        send_frame(
            &mut write,
            &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
        )
        .await;
        for frame in [question_frame(), question_frame()] {
            send_frame(&mut write, &frame).await;
        }
        std::future::pending::<()>().await;
    });

    let one_run = Limits {
        runs_per_hour: std::num::NonZeroU32::new(1).expect("one"),
        run_length: std::time::Duration::from_mins(20),
    };
    let notifier = Arc::new(SlowNotifier::default());
    let looping = super::run::supervise(sources, one_run, Arc::new(ShortRunner), Arc::clone(&notifier));
    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(90), looping).await else {
        panic!("the loop goes on while the fake daemon stays open");
    };
    daemon.abort();

    assert_eq!(*notifier.sent.lock().expect("the notices lock"), 1);
}

#[test]
fn the_run_sees_the_skills_under_both_names() {
    let dir = tempfile::tempdir().expect("temp dir");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    let work_dir = dir.path().join("state");
    std::fs::create_dir_all(skills_dir.join("team-agents-supervise")).expect("skills dir");
    std::fs::write(skills_dir.join("team-agents-supervise/SKILL.md"), "# Supervise skill\n").expect("skill file");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    std::fs::write(documents_dir.join("goals.md"), "# Goals\n").expect("goals file");

    let layout = super::model::RunLayout {
        work_dir: work_dir.clone(),
        skills_dir,
        documents_dir,
        supervisor_documents: Vec::new(),
        project_documents: Vec::new(),
    };

    let wake =
        super::model::prepare_work_dir(&layout, &[WakeEvent::Question, WakeEvent::Merge]).expect("prepare first run");
    assert_eq!(wake, work_dir.join("wake.md"));
    assert_eq!(
        std::fs::read_to_string(work_dir.join(".claude/skills/team-agents-supervise/SKILL.md")).expect("claude skill"),
        "# Supervise skill\n"
    );
    assert_eq!(
        std::fs::read_to_string(work_dir.join(".agents/skills/team-agents-supervise/SKILL.md")).expect("agents skill"),
        "# Supervise skill\n"
    );
    assert_eq!(
        std::fs::read_to_string(work_dir.join("skills/team-agents-supervise/SKILL.md")).expect("skills dir"),
        "# Supervise skill\n"
    );
    assert_eq!(
        std::fs::read_to_string(work_dir.join("documents/goals.md")).expect("documents dir"),
        "# Goals\n"
    );
    assert!(work_dir.join("notes.md").is_file(), "notes.md must be created");
    assert!(work_dir.join("decisions.md").is_file(), "decisions.md must be created");
    let wake_text = std::fs::read_to_string(&wake).expect("read wake.md");
    assert!(
        wake_text.contains("question"),
        "wake.md must list question: {wake_text:?}"
    );
    assert!(wake_text.contains("merge"), "wake.md must list merge: {wake_text:?}");

    std::fs::write(work_dir.join("notes.md"), "kept note\n").expect("write notes");
    std::fs::write(work_dir.join("decisions.md"), "kept decision\n").expect("write decisions");

    super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("prepare second run");
    assert_eq!(
        std::fs::read_to_string(work_dir.join("notes.md")).expect("read kept notes"),
        "kept note\n"
    );
    assert_eq!(
        std::fs::read_to_string(work_dir.join("decisions.md")).expect("read kept decisions"),
        "kept decision\n"
    );
    let second_wake = std::fs::read_to_string(&wake).expect("read second wake.md");
    assert!(
        second_wake.contains("tick"),
        "second wake.md must list tick: {second_wake:?}"
    );
    assert!(
        !second_wake.contains("question"),
        "second wake.md must replace previous events"
    );
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "end-to-end fixture setup and mount assertions")]
async fn the_run_cannot_read_outside_its_mounts() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    let supervisor_dir = dir.path().join("supervisors/alpha");
    let prompts_dir = dir.path().join("prompts");
    let outside_dir = dir.path().join("outside");
    let bin_dir = dir.path().join("bin");
    for path in [
        skills_dir.join("team-agents-supervise"),
        documents_dir.clone(),
        supervisor_dir.clone(),
        prompts_dir.join("supervisor"),
        outside_dir.clone(),
        bin_dir.clone(),
    ] {
        std::fs::create_dir_all(&path).expect("create test dir");
    }
    std::fs::write(skills_dir.join("team-agents-supervise/SKILL.md"), "# Skill\n").expect("write skill");
    std::fs::write(supervisor_dir.join("token"), "token-alpha\n").expect("write token");
    std::fs::write(outside_dir.join("secret.txt"), "top-secret\n").expect("write outside secret");
    std::fs::write(
        prompts_dir.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\nEvents:\n{{events}}\n",
    )
    .expect("write wake prompt");

    let rules_capture = dir.path().join("captured-rules.json");
    let cli_capture = dir.path().join("captured-cli.txt");
    let fake_cli = bin_dir.join("fake-claude");
    std::fs::write(
        &fake_cli,
        format!(
            "#!/bin/sh\nset -eu\nprintf 'DIR=%s\\nARGS=%s\\n' \"$AGENT_SUPERVISOR_DIR\" \"$*\" > {}\n",
            cli_capture.display()
        ),
    )
    .expect("write fake cli");
    std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).expect("chmod fake cli");

    let fake_agent = bin_dir.join("fake-agent");
    std::fs::write(
        &fake_agent,
        format!(
            "#!/bin/sh\nset -eu\n[ \"$1\" = sandbox-exec ] && [ \"$2\" = --rules ] && [ \"$4\" = -- ]\ncp \"$3\" {}\nshift 4\nexec \"$@\"\n",
            rules_capture.display()
        ),
    )
    .expect("write fake agent");
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake agent");

    let config = super::model::SandboxedRunConfig {
        name: "alpha".parse().expect("supervisor name"),
        cli: agent_core::kinds::CliKind::Claude,
        program: fake_cli.to_string_lossy().into_owned().parse().expect("program"),
        model: None,
        extra_args: agent_core::config::CliArgs::default(),
        context: None,
        output: None,
        account_env: claude_account_env(&dir.path().join("account")),
        layout: super::model::RunLayout {
            work_dir: work_dir.clone(),
            skills_dir: skills_dir.clone(),
            documents_dir: documents_dir.clone(),
            supervisor_documents: Vec::new(),
            project_documents: Vec::new(),
        },
        agents_home: dir.path().join("agents-rs"),
        supervisor_dir: supervisor_dir.clone(),
        prompts_dir,
        readable_mounts: vec![bin_dir.clone()],
        connectable_sockets: vec![dir.path().join("supervisor-socket")],
        agent_bin: fake_agent,
        run_timeout: Duration::from_secs(30),
    };

    super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Question])
        .await
        .expect("sandboxed model run succeeds");

    let rules_text = std::fs::read_to_string(&rules_capture).expect("sandbox-exec must be given rules JSON");
    let parsed = agent_runtime::sandbox::SandboxRules::parse(&rules_text).expect("rules JSON must be valid");
    let readable = parsed.readable().expect("supervisor runs must use full sandbox mode");
    assert!(
        readable.iter().any(|p| p.as_path() == skills_dir.as_path()),
        "skills_dir must be readable: {readable:?}"
    );
    assert!(
        readable.iter().any(|p| p.as_path() == documents_dir.as_path()),
        "documents_dir must be readable: {readable:?}"
    );
    assert!(
        readable.iter().any(|p| p.as_path() == supervisor_dir.as_path()),
        "supervisor_dir must be readable: {readable:?}"
    );
    assert!(
        readable
            .iter()
            .all(|p| !outside_dir.starts_with(p.as_path()) && !p.as_path().starts_with(&outside_dir)),
        "outside directory must not be readable: {readable:?}"
    );
    assert!(
        parsed
            .writable()
            .iter()
            .all(|p| !outside_dir.starts_with(p.as_path()) && !p.as_path().starts_with(&outside_dir)),
        "outside directory must not be writable"
    );
    assert!(
        parsed
            .writable()
            .iter()
            .all(|p| p.as_path() != supervisor_dir.as_path()),
        "supervisor_dir must be read-only, not writable"
    );

    let captured = std::fs::read_to_string(&cli_capture).expect("fake CLI must have been executed");
    assert!(
        captured.contains(&format!("DIR={}", supervisor_dir.display())),
        "AGENT_SUPERVISOR_DIR must be set: {captured:?}"
    );
    assert!(
        captured.contains("Supervisor alpha") && captured.contains("question"),
        "rendered wake prompt must reach CLI: {captured:?}"
    );
}

#[tokio::test]
async fn a_run_past_run_minutes_is_stopped() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    let supervisor_dir = dir.path().join("supervisors/alpha");
    let prompts_dir = dir.path().join("prompts");
    let bin_dir = dir.path().join("bin");
    for path in [
        skills_dir.clone(),
        documents_dir.clone(),
        supervisor_dir.clone(),
        prompts_dir.join("supervisor"),
        bin_dir.clone(),
    ] {
        std::fs::create_dir_all(&path).expect("create test dir");
    }
    std::fs::write(
        prompts_dir.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");

    let finished_marker = dir.path().join("finished.txt");
    let fake_cli = bin_dir.join("slow-claude");
    std::fs::write(
        &fake_cli,
        format!(
            "#!/bin/sh\nset -eu\nsleep 2\nprintf done > {}\n",
            finished_marker.display()
        ),
    )
    .expect("write slow cli");
    std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).expect("chmod slow cli");

    let fake_agent = bin_dir.join("fake-agent");
    std::fs::write(&fake_agent, "#!/bin/sh\nset -eu\nshift 4\nexec \"$@\"\n").expect("write fake agent");
    std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o755)).expect("chmod fake agent");

    let limit = Duration::from_millis(150);
    let config = super::model::SandboxedRunConfig {
        name: "alpha".parse().expect("supervisor name"),
        cli: agent_core::kinds::CliKind::Claude,
        program: fake_cli.to_string_lossy().into_owned().parse().expect("program"),
        model: None,
        extra_args: agent_core::config::CliArgs::default(),
        context: None,
        output: None,
        account_env: claude_account_env(&dir.path().join("account")),
        layout: super::model::RunLayout {
            work_dir,
            skills_dir,
            documents_dir,
            supervisor_documents: Vec::new(),
            project_documents: Vec::new(),
        },
        agents_home: dir.path().join("agents-rs"),
        supervisor_dir,
        prompts_dir,
        readable_mounts: vec![bin_dir],
        connectable_sockets: Vec::new(),
        agent_bin: fake_agent,
        run_timeout: limit,
    };

    let err = super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a run past run_minutes must be stopped");

    assert!(
        matches!(err, super::model::ModelError::TimedOut { limit: got } if got == limit),
        "expected ModelError::TimedOut, got {err:?}"
    );
    assert!(
        !finished_marker.exists(),
        "timed-out process must be stopped before finishing"
    );
}

#[test]
fn parse_wait_line_distinguishes_harness_and_agent_owners() {
    use agent_core::supervise::RoundOwner;

    let expected_ts: Timestamp = "2026-11-22T03:12:00Z".parse().expect("timestamp");

    assert_eq!(
        super::socket::parse_wait_line(
            "the queued run of its task to start, owed by the harness since 2026-11-22T03:12:00Z, after the run of codex-1 in team-20261122-140915-aaaa"
        ),
        Some((RoundOwner::Harness, expected_ts))
    );
    assert_eq!(
        super::socket::parse_wait_line("a review of PR #1, owed by the reviewers since 2026-11-22T03:12:00Z"),
        Some((RoundOwner::Agent, expected_ts))
    );
    assert_eq!(
        super::socket::parse_wait_line("a fix, owed by the lead since 2026-11-22T03:12:00Z"),
        Some((RoundOwner::Agent, expected_ts))
    );
    assert_eq!(
        super::socket::parse_wait_line("an answer of the human, owed by the human since 2026-11-22T03:12:00Z"),
        Some((RoundOwner::Agent, expected_ts))
    );
    assert_eq!(
        super::socket::parse_wait_line("GitHub: open PR, tried 1 time, next try 2026-11-22 03:13"),
        None
    );
    assert_eq!(super::socket::parse_wait_line("nothing: this is a defect"), None);
    assert_eq!(super::socket::parse_wait_line("a fix, owed by the lead"), None);
}

#[test]
fn parse_wait_line_reads_the_rfc3339_form_the_daemon_writes() {
    use agent_core::supervise::RoundOwner;

    let expected: Timestamp = "2026-11-21T00:07:09Z".parse().expect("timestamp");
    assert_eq!(
        super::socket::parse_wait_line("a fix, owed by the lead since 2026-11-21T00:07:09Z"),
        Some((RoundOwner::Agent, expected))
    );
    assert_eq!(
        super::socket::parse_wait_line("a fix, owed by the lead since 2026-11-21T00:07:09Z, after a run"),
        Some((RoundOwner::Agent, expected))
    );
    assert_eq!(
        super::socket::parse_wait_line(
            "the queued run of its task to start, owed by the harness since 2026-11-21T00:07:09Z"
        ),
        Some((RoundOwner::Harness, expected))
    );
}

#[tokio::test]
async fn open_round_waits_returns_the_daemons_waiting_lines() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let round = "round-20261226-223629-aaaa";
    let wait = "a fix, owed by the lead since 2026-11-21T00:07:09Z";
    let daemon = serve_rounds(&socket, vec![team_with_open_rounds(&[round])], vec![(round, wait)]);

    let waits = SupervisorLink::open_round_waits(&socket, ControlToken::new("token-alpha".to_owned()))
        .await
        .expect("open rounds are read");

    daemon.abort();
    assert_eq!(waits, vec![(round.parse().expect("round id"), wait.to_owned())]);
}

#[tokio::test]
async fn open_round_waits_refuses_an_unexpected_status_reply() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let listener = UnixListener::bind(&socket).expect("bind fake socket");
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let line = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .expect("read")
            .expect("request line");
        let request: Request = serde_json::from_str(&line).expect("request");
        let unexpected = Frame::Response(Response::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        ));
        send_frame(&mut write, &unexpected).await;
    });

    let error = SupervisorLink::open_round_waits(&socket, ControlToken::new("token-alpha".to_owned()))
        .await
        .expect_err("an unexpected reply must be refused");

    daemon.await.expect("fake daemon ends");
    assert!(matches!(error, LinkError::Refused(_)), "{error:?}");
}

#[tokio::test]
async fn poll_stalls_counts_new_agent_stalls_and_skips_harness_rounds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let agent_round = "round-20261226-223629-aaaa";
    let harness_round = "round-20261226-223629-bbbb";
    let agent_wait = "a fix, owed by the lead since 2026-11-21T00:07:09Z";
    let harness_wait = "the queued run of its task to start, owed by the harness since 2026-11-21T00:07:09Z";
    let daemon = serve_rounds(
        &socket,
        vec![team_with_open_rounds(&[agent_round, harness_round])],
        vec![(agent_round, agent_wait), (harness_round, harness_wait)],
    );
    let token = ControlToken::new("token-alpha".to_owned());
    let since: Timestamp = "2026-11-21T00:07:09Z".parse().expect("timestamp");
    let now: Timestamp = "2026-11-21T00:47:09Z".parse().expect("timestamp");
    let mut reported = std::collections::BTreeSet::new();

    let first = super::run::poll_stalls(
        &socket,
        &token,
        std::time::Duration::from_mins(30),
        &mut reported,
        now.as_utc(),
    )
    .await;
    let second = super::run::poll_stalls(
        &socket,
        &token,
        std::time::Duration::from_mins(30),
        &mut reported,
        now.as_utc(),
    )
    .await;

    daemon.abort();
    assert_eq!(first, 1);
    assert_eq!(second, 0);
    assert_eq!(
        reported,
        std::collections::BTreeSet::from([(agent_round.parse().expect("round id"), since)])
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_agent_round_wakes_the_supervisor_once_and_a_harness_round_never() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let round = "round-20261226-223629-aaaa";
    let wait = "a fix, owed by the lead since 2020-01-01T00:00:00Z";
    let daemon = serve_rounds(&socket, vec![team_with_open_rounds(&[round])], vec![(round, wait)]);
    let runner = Arc::new(RecordingRunner::default());
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = socket.clone();
    let looping = super::run::supervise_with_stall(
        sources,
        limits(),
        Some(std::time::Duration::from_mins(30)),
        Arc::clone(&runner),
        Arc::new(CountingNotifier::default()),
    );
    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(360), looping).await else {
        panic!("the loop goes on while the daemon stays open");
    };
    daemon.abort();
    assert_eq!(
        runner.runs.lock().expect("the runs lock").clone(),
        vec![vec![WakeEvent::Stall]]
    );

    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    let wait = "the queued run of its task to start, owed by the harness since 2020-01-01T00:00:00Z";
    let daemon = serve_rounds(&socket, vec![team_with_open_rounds(&[round])], vec![(round, wait)]);
    let runner = Arc::new(RecordingRunner::default());
    let mut sources = sources_without_daemon(dir.path());
    sources.socket = socket;
    let looping = super::run::supervise_with_stall(
        sources,
        limits(),
        Some(std::time::Duration::from_mins(30)),
        Arc::clone(&runner),
        Arc::new(CountingNotifier::default()),
    );
    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(360), looping).await else {
        panic!("the loop goes on while the daemon stays open");
    };
    daemon.abort();
    assert!(runner.runs.lock().expect("the runs lock").is_empty());
}

#[tokio::test]
async fn a_timed_out_run_leaves_no_child_process_behind() {
    let dir = tempfile::tempdir().expect("temp dir");
    let marker = dir.path().join("alive.txt");
    let account_env = claude_account_env(&dir.path().join("account"));
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        account_env,
        &format!(
            "#!/bin/sh\nset -eu\n(sleep 1; printf alive > {}) &\nwait\n",
            marker.display()
        ),
        std::time::Duration::from_millis(150),
    );

    let error = super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a run past its limit is stopped");
    assert!(
        matches!(error, super::model::ModelError::TimedOut { .. }),
        "expected TimedOut, got {error:?}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(1800)).await;
    assert!(!marker.exists(), "a child started by the CLI must not outlive the run");
}

#[tokio::test]
async fn the_run_grants_the_fixed_cli_state_and_a_private_temp_dir() {
    let dir = tempfile::tempdir().expect("temp dir");
    let capture = dir.path().join("tmpdir.txt");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Gemini,
        std::collections::BTreeMap::new(),
        &format!("#!/bin/sh\nset -eu\nprintf '%s' \"$TMPDIR\" > {}\n", capture.display()),
        std::time::Duration::from_secs(30),
    );
    let rules_capture = dir.path().join("captured-rules.json");
    let work_dir = config.layout.work_dir.clone();
    let expected_temp = work_dir.join("tmp");
    let expected_gemini = dir.path().join("state/.gemini");

    super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect("gemini run succeeds");

    let rules_text = std::fs::read_to_string(rules_capture).expect("rules captured");
    let parsed = agent_runtime::sandbox::SandboxRules::parse(&rules_text).expect("valid rules");
    assert!(
        parsed
            .writable()
            .iter()
            .any(|p| p.as_path() == expected_gemini.as_path()),
        "gemini fixed state must be writable: {:?}",
        parsed.writable()
    );
    assert!(
        parsed
            .cli_state()
            .iter()
            .any(|p| p.as_path() == expected_gemini.as_path()),
        "gemini fixed state must be the run's cli_state: {:?}",
        parsed.cli_state()
    );
    assert!(
        parsed.writable().iter().any(|p| p.as_path() == work_dir.as_path()),
        "the work directory must be writable, covering its tmp child: {:?}",
        parsed.writable()
    );
    assert!(
        parsed.writable().iter().all(|p| p.as_path() != expected_temp.as_path()),
        "the tmp child must not be granted separately: {:?}",
        parsed.writable()
    );
    assert_eq!(
        std::fs::read_to_string(&capture).expect("TMPDIR captured"),
        expected_temp.display().to_string()
    );
}

#[tokio::test]
async fn a_run_without_the_cli_state_variable_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        std::collections::BTreeMap::new(),
        "#!/bin/sh\nexit 0\n",
        std::time::Duration::from_secs(30),
    );
    let expected = dir.path().join("state/.claude");

    let error = super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a CLI without its state variable must be refused");

    assert!(
        matches!(
            error,
            super::model::ModelError::MissingCliState { variable: "CLAUDE_CONFIG_DIR", ref directory } if *directory == expected
        ),
        "expected MissingCliState for CLAUDE_CONFIG_DIR in {expected:?}, got {error:?}"
    );
}

#[tokio::test]
async fn the_run_sets_home_to_the_state_volume() {
    let dir = tempfile::tempdir().expect("temp dir");
    let capture = dir.path().join("home.txt");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        &format!("#!/bin/sh\nset -eu\nprintf '%s' \"$HOME\" > {}\n", capture.display()),
        std::time::Duration::from_secs(30),
    );
    let expected = dir.path().join("state");

    super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect("the run succeeds");

    assert_eq!(
        std::fs::read_to_string(&capture).expect("HOME captured"),
        expected.display().to_string()
    );
}

#[tokio::test]
async fn the_run_overrides_an_account_home_with_the_state_volume() {
    let dir = tempfile::tempdir().expect("temp dir");
    let capture = dir.path().join("home.txt");
    let mut account_env = claude_account_env(&dir.path().join("account"));
    let account_home = dir.path().join("account-home");
    std::fs::create_dir_all(&account_home).expect("create account home");
    account_env.insert("HOME".parse().expect("env name"), account_home.display().to_string());
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        account_env,
        &format!("#!/bin/sh\nset -eu\nprintf '%s' \"$HOME\" > {}\n", capture.display()),
        std::time::Duration::from_secs(30),
    );
    let expected = dir.path().join("state");

    super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect("the run succeeds");

    assert_eq!(
        std::fs::read_to_string(&capture).expect("HOME captured"),
        expected.display().to_string()
    );
}

#[tokio::test]
async fn a_symlinked_tmp_directory_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket_dir = dir.path().join("supervisor-socket");
    std::fs::create_dir_all(&socket_dir).expect("create socket dir");
    std::fs::write(socket_dir.join("supervisor.sock"), "socket").expect("write socket");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/bin/sh\nexit 0\n",
        std::time::Duration::from_secs(30),
    );
    std::fs::create_dir_all(&config.layout.work_dir).expect("create work dir");
    let tmp = config.layout.work_dir.join("tmp");
    std::os::unix::fs::symlink(&socket_dir, &tmp).expect("link tmp to the socket dir");

    let error = super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a symlinked tmp directory must be refused");

    assert!(
        matches!(&error, super::model::ModelError::Io(_, path, _) if *path == tmp),
        "expected a temp-dir error for {tmp:?}, got {error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(socket_dir.join("supervisor.sock")).expect("socket unchanged"),
        "socket"
    );
}

#[tokio::test]
async fn a_model_planted_run_symlink_does_not_change_its_target() {
    for link_run_dir in [true, false] {
        let dir = tempfile::tempdir().expect("temp dir");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).expect("create outside");
        let target = outside.join("sandbox-rules.json");
        std::fs::write(&target, "untouched\n").expect("write target");
        let config = sandboxed_config(
            dir.path(),
            agent_core::kinds::CliKind::Claude,
            claude_account_env(&dir.path().join("account")),
            "#!/bin/sh\nexit 0\n",
            std::time::Duration::from_secs(30),
        );
        let work_dir = config.layout.work_dir.clone();
        std::fs::create_dir_all(&work_dir).expect("create work dir");
        let run_dir = work_dir.join(".run");
        if link_run_dir {
            std::os::unix::fs::symlink(&outside, &run_dir).expect("link .run to outside");
        } else {
            std::fs::create_dir_all(&run_dir).expect("create .run");
            std::os::unix::fs::symlink(&target, run_dir.join("sandbox-rules.json")).expect("link rules");
        }

        super::model::SandboxedModelRun::new(config)
            .run_once(&[WakeEvent::Tick])
            .await
            .expect("the run succeeds");

        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "untouched\n",
            "the planted symlink target must not be overwritten"
        );
        assert!(
            !outside.join("claude-settings.json").exists(),
            "run files must not be written into the symlink target"
        );
    }
}

#[test]
fn prepare_work_dir_refuses_symlinked_wake_file_and_skill_parents() {
    for case in ["wake.md", ".claude", ".agents"] {
        let dir = tempfile::tempdir().expect("temp dir");
        let work_dir = dir.path().join("state/work");
        let skills_dir = dir.path().join("repo/skills");
        let documents_dir = dir.path().join("supervision/documents");
        let outside = dir.path().join("outside");
        for path in [&work_dir, &skills_dir, &documents_dir, &outside] {
            std::fs::create_dir_all(path).expect("create dir");
        }
        let target = outside.join("target.txt");
        std::fs::write(&target, "untouched\n").expect("write target");
        let linked = work_dir.join(case);
        let link_target = if case == "wake.md" {
            target.as_path()
        } else {
            outside.as_path()
        };
        std::os::unix::fs::symlink(link_target, &linked).expect("plant symlink");
        let layout = super::model::RunLayout {
            work_dir: work_dir.clone(),
            skills_dir,
            documents_dir,
            supervisor_documents: Vec::new(),
            project_documents: Vec::new(),
        };

        let error = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick])
            .expect_err("a symlinked work directory entry must be refused");

        assert!(
            matches!(&error, super::model::ModelError::Io(_, path, _) if *path == linked),
            "expected an error for {linked:?}, got {error:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "untouched\n",
            "the planted symlink target must not be overwritten"
        );
        if case != "wake.md" {
            assert!(
                !outside.join("skills").exists(),
                "a symlinked parent must not receive the skills link"
            );
        }
    }
}

#[tokio::test]
async fn a_symlinked_run_config_file_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create outside");
    let target = outside.join("mcp_config.json");
    std::fs::write(&target, "untouched\n").expect("write target");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Gemini,
        std::collections::BTreeMap::new(),
        "#!/bin/sh\nexit 0\n",
        std::time::Duration::from_secs(30),
    );
    let work_dir = config.layout.work_dir.clone();
    let agents = work_dir.join(".agents");
    std::fs::create_dir_all(&agents).expect("create .agents");
    let linked = agents.join("mcp_config.json");
    std::os::unix::fs::symlink(&target, &linked).expect("plant config symlink");

    let error = super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a symlinked run config file must be refused");

    assert!(
        matches!(&error, super::model::ModelError::Io(_, path, _) if *path == linked),
        "expected an error for {linked:?}, got {error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("read target"),
        "untouched\n",
        "the planted config symlink target must not be overwritten"
    );
}

#[tokio::test]
async fn an_overlapping_grant_or_symlinked_private_run_dir_is_refused() {
    for (overlapping, link_run_dir, expect_grant) in [(true, false, true), (true, true, false), (false, true, false)] {
        let dir = tempfile::tempdir().expect("temp dir");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).expect("create outside");
        let target = outside.join("sandbox-rules.json");
        std::fs::write(&target, "untouched\n").expect("write target");
        let mut account_env = claude_account_env(&dir.path().join("account"));
        if overlapping {
            let state_run = dir.path().join("state/.run");
            account_env.insert(
                "CLAUDE_CONFIG_DIR".parse().expect("env name"),
                state_run.display().to_string(),
            );
        }
        let config = sandboxed_config(
            dir.path(),
            agent_core::kinds::CliKind::Claude,
            account_env,
            "#!/bin/sh\nexit 0\n",
            std::time::Duration::from_secs(30),
        );
        let work_dir = config.layout.work_dir.clone();
        std::fs::create_dir_all(&work_dir).expect("create work dir");
        let run_dir = work_dir.parent().expect("state dir").join(".run");
        if link_run_dir {
            std::os::unix::fs::symlink(&outside, &run_dir).expect("link .run to outside");
        } else {
            std::fs::create_dir_all(&run_dir).expect("create .run");
            std::os::unix::fs::symlink(&target, run_dir.join("sandbox-rules.json")).expect("link rules");
        }

        let error = super::model::SandboxedModelRun::new(config)
            .run_once(&[WakeEvent::Tick])
            .await
            .expect_err("a private run directory that is granted or linked must be refused");

        if expect_grant {
            assert!(
                matches!(error, super::model::ModelError::RunDirGranted(_)),
                "expected RunDirGranted, got {error:?}"
            );
        } else {
            assert!(
                matches!(error, super::model::ModelError::RunDirNotDirectory(_)),
                "expected RunDirNotDirectory, got {error:?}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "untouched\n",
            "the refused run must not write into the link target"
        );
        assert!(
            !outside.join("claude-settings.json").exists(),
            "the refused run must not write run files into the link target"
        );
    }
}

#[tokio::test]
async fn the_run_joins_a_cgroup_with_the_configured_limits_and_kills_it_on_completion() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("cg");
    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 50,
        tasks_max: 32,
    };
    let tree = fake_cgroup_tree(&base, limits);
    let cgroup_capture = dir.path().join("cgroup.txt");
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/bin/sh\nexit 0\n",
        std::time::Duration::from_secs(30),
    );
    config.agent_bin = cgroup_fake_agent(&dir.path().join("bin"), &cgroup_capture);

    super::model::SandboxedModelRun::new(config)
        .with_cgroup_tree(Some(tree))
        .run_once(&[WakeEvent::Tick])
        .await
        .expect("the run succeeds");

    let cg = PathBuf::from(
        std::fs::read_to_string(&cgroup_capture)
            .expect("cgroup path captured")
            .trim(),
    );
    assert!(cg.starts_with(base.join("runs")), "unexpected cgroup path {cg:?}");
    assert_eq!(
        std::fs::read_to_string(cg.join("memory.max")).expect("memory.max"),
        "67108864\n"
    );
    assert_eq!(
        std::fs::read_to_string(cg.join("cpu.max")).expect("cpu.max"),
        "50000 100000\n"
    );
    assert_eq!(std::fs::read_to_string(cg.join("pids.max")).expect("pids.max"), "32\n");
    assert_eq!(
        std::fs::read_to_string(cg.join("cgroup.kill")).expect("cgroup.kill"),
        "1\n"
    );
}

#[tokio::test]
async fn a_run_does_not_create_a_missing_cgroup_procs_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("cg");
    let tree = fake_cgroup_tree(
        &base,
        RunLimits {
            memory_max_mib: 64,
            cpu_percent: 0,
            tasks_max: 32,
        },
    );
    let cgroup_capture = dir.path().join("cgroup.txt");
    let marker = dir.path().join("cli-started");
    let fake_agent = dir.path().join("bin/missing-procs-agent");
    std::fs::create_dir_all(dir.path().join("bin")).expect("create bin dir");
    write_executable(
        &fake_agent,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --cgroup) cg=\"$2\"; shift 2 ;;\n    --rules) shift 2 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\n[ -f \"$cg/cgroup.procs\" ] || exit 3\nprintf '%s\\n' \"$cg\" > {}\nprintf 'populated 0\\n' > \"$cg/cgroup.events\"\nexec \"$@\"\n",
            cgroup_capture.display()
        ),
    );
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        &format!("#!/bin/sh\nset -eu\n: > {}\nexit 0\n", marker.display()),
        std::time::Duration::from_secs(30),
    );
    config.agent_bin = fake_agent;

    let error = super::model::SandboxedModelRun::new(config)
        .with_cgroup_tree(Some(tree))
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a base that is not cgroupfs has no cgroup.procs, so the join fails");

    assert!(
        matches!(&error, super::model::ModelError::Exited(status) if status.code() == Some(3)),
        "expected the fake join to fail with exit 3, got {error:?}"
    );
    assert!(!marker.exists(), "the CLI must not start when the cgroup join fails");
}

#[tokio::test]
async fn a_timed_out_run_kills_its_cgroup() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("cg");
    let tree = fake_cgroup_tree(
        &base,
        RunLimits {
            memory_max_mib: 64,
            cpu_percent: 0,
            tasks_max: 32,
        },
    );
    let cgroup_capture = dir.path().join("cgroup.txt");
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/bin/sh\nset -eu\nsleep 5\n",
        std::time::Duration::from_millis(150),
    );
    config.agent_bin = cgroup_fake_agent(&dir.path().join("bin"), &cgroup_capture);

    let error = super::model::SandboxedModelRun::new(config)
        .with_cgroup_tree(Some(tree))
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a run past its limit is stopped");

    assert!(
        matches!(error, super::model::ModelError::TimedOut { .. }),
        "expected TimedOut, got {error:?}"
    );
    let cg = PathBuf::from(
        std::fs::read_to_string(&cgroup_capture)
            .expect("cgroup path captured")
            .trim(),
    );
    assert_eq!(
        std::fs::read_to_string(cg.join("cgroup.kill")).expect("cgroup.kill"),
        "1\n"
    );
}

#[tokio::test]
async fn a_timed_out_child_in_another_process_group_is_stopped_promptly() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("cg");
    let tree = fake_cgroup_tree(
        &base,
        RunLimits {
            memory_max_mib: 0,
            cpu_percent: 0,
            tasks_max: 32,
        },
    );
    let cgroup_capture = dir.path().join("cgroup.txt");
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/usr/bin/python3\nimport os, time\nos.setpgid(0, os.getpgid(os.getppid()))\ntime.sleep(5)\n",
        std::time::Duration::from_millis(150),
    );
    config.agent_bin = cgroup_fake_agent(&dir.path().join("bin"), &cgroup_capture);
    let runner = super::model::SandboxedModelRun::new(config).with_cgroup_tree(Some(tree));

    let timed = tokio::time::timeout(std::time::Duration::from_secs(1), runner.run_once(&[WakeEvent::Tick])).await;
    let error = timed
        .expect("a timed-out run must not wait for a child that left its process group")
        .expect_err("a run past its limit is stopped");

    assert!(
        matches!(error, super::model::ModelError::TimedOut { .. }),
        "expected TimedOut, got {error:?}"
    );
    let cg = PathBuf::from(
        std::fs::read_to_string(&cgroup_capture)
            .expect("cgroup path captured")
            .trim(),
    );
    assert_eq!(
        std::fs::read_to_string(cg.join("cgroup.kill")).expect("cgroup.kill"),
        "1\n"
    );
}

#[tokio::test]
async fn a_cancelled_run_kills_its_cgroup() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("cg");
    let tree = fake_cgroup_tree(
        &base,
        RunLimits {
            memory_max_mib: 64,
            cpu_percent: 0,
            tasks_max: 32,
        },
    );
    let cgroup_capture = dir.path().join("cgroup.txt");
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/bin/sh\nset -eu\nsleep 5\n",
        std::time::Duration::from_secs(30),
    );
    config.agent_bin = cgroup_fake_agent(&dir.path().join("bin"), &cgroup_capture);
    let runner = super::model::SandboxedModelRun::new(config).with_cgroup_tree(Some(tree));

    let timed = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        runner.run_once(&[WakeEvent::Tick]),
    )
    .await;
    assert!(timed.is_err(), "the sleeping run is cancelled by the timeout");
    let cg = PathBuf::from(
        std::fs::read_to_string(&cgroup_capture)
            .expect("cgroup path captured")
            .trim(),
    );
    assert_eq!(
        std::fs::read_to_string(cg.join("cgroup.kill")).expect("cgroup.kill"),
        "1\n"
    );
}

#[test]
fn a_missing_cgroup_base_refuses_the_supervisor_run() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (home, prompts_dir, args, marker) = supervisor_run_fixture(dir.path());
    let error = super::execute_with_agent_and_cgroup_base(
        &home,
        &prompts_dir,
        &args,
        dir.path().join("unused-agent"),
        Err(CgroupBaseError::Read {
            path: dir.path().join("missing-cgroup/cgroup.procs"),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing cgroup"),
        }),
    )
    .expect_err("a run without a cgroup base must be refused");

    assert!(matches!(&error, super::SuperviseError::CgroupBase(_)));
    let message = error.to_string();
    assert!(message.contains("cgroup base"), "message names the cause: {message:?}");
    assert!(
        message.contains("writable /sys/fs/cgroup"),
        "message names the fix: {message:?}"
    );
    assert!(
        message.contains("cgroupns=private"),
        "message names the quadlet fix: {message:?}"
    );
    assert!(!marker.exists(), "the model run must not start without a cgroup");
}

#[test]
fn a_cgroup_base_without_controllers_refuses_the_supervisor_run() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (home, prompts_dir, mut args, marker) = supervisor_run_fixture(dir.path());
    let base = dir.path().join("not-a-cgroup");
    std::fs::create_dir_all(&base).expect("create base dir");
    args.cgroup_base = Some(base);

    let error = super::execute_with_agent(&home, &prompts_dir, &args, dir.path().join("unused-agent"))
        .expect_err("a base without cgroup.controllers must be refused");
    assert!(
        matches!(&error, super::SuperviseError::CgroupBase(CgroupBaseError::MissingControllersFile { path }) if path.ends_with("cgroup.controllers")),
        "expected MissingControllersFile, got {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("cgroup base"), "message names the cause: {message:?}");
    assert!(
        message.contains("writable /sys/fs/cgroup"),
        "message names the fix: {message:?}"
    );
    assert!(!marker.exists(), "the model run must not start without a cgroup");

    let file = dir.path().join("not-a-dir");
    std::fs::write(&file, "file").expect("write file");
    args.cgroup_base = Some(file);
    let error = super::execute_with_agent(&home, &prompts_dir, &args, dir.path().join("unused-agent"))
        .expect_err("a base that is not a directory must be refused");
    assert!(
        matches!(
            &error,
            super::SuperviseError::CgroupBase(CgroupBaseError::NotADirectory { .. })
        ),
        "expected NotADirectory, got {error:?}"
    );
    assert!(!marker.exists(), "the model run must not start without a cgroup");
}

#[test]
fn an_explicit_cgroup_base_is_used_for_the_run_cgroup() {
    use std::io::{BufRead, BufReader as StdBufReader, Write};

    let dir = tempfile::tempdir().expect("temp dir");
    let (home, prompts_dir, mut args, _marker) = supervisor_run_fixture(dir.path());
    std::fs::write(dir.path().join("agents-rs/supervisors/alpha/token"), "token-alpha\n").expect("write token");
    write_executable(&dir.path().join("fake-claude"), "#!/bin/sh\nexit 7\n");
    let base = fake_cgroup_base(dir.path());
    let capture = dir.path().join("cgroup.txt");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    let fake_agent = bin_dir.join("fake-agent");
    write_executable(
        &fake_agent,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --cgroup) cg=\"$2\"; shift 2 ;;\n    --rules) shift 2 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\n: > \"$cg/cgroup.procs\"\nprintf '%s\\n' \"$cg\" > {}\nprintf 'populated 0\\n' > \"$cg/cgroup.events\"\nexec \"$@\"\n",
            capture.display()
        ),
    );
    args.cgroup_base = Some(base.clone());

    let socket = home.supervisor_socket_file();
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut line = String::new();
        StdBufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let Ok(request) = serde_json::from_str::<Request>(&line) else {
            return;
        };
        let subscribed = Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] }));
        for frame in [subscribed, question_frame()] {
            let encoded = serde_json::to_string(&frame).expect("encode frame");
            writeln!(writer, "{encoded}").expect("write frame");
        }
    });

    let error = super::execute_with_agent(&home, &prompts_dir, &args, fake_agent)
        .expect_err("fake CLI exits 7 after proving the cgroup join");
    match std::os::unix::net::UnixStream::connect(&socket) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {}
        Err(error) => panic!("cannot unblock fake daemon: {error}"),
    }
    daemon.join().expect("fake daemon thread");

    assert!(
        matches!(
            error,
            super::SuperviseError::Loop(super::run::LoopError::Run(super::run::RunFailure::Model(
                super::model::ModelError::Exited(_)
            )))
        ),
        "expected sandboxed fake CLI exit after joining the cgroup, got {error:?}"
    );
    let cg = PathBuf::from(std::fs::read_to_string(&capture).expect("cgroup path captured").trim());
    assert!(
        cg.starts_with(base.join("runs")),
        "the explicit base must hold the run cgroup: {cg:?}"
    );
}

#[test]
fn configured_repository_clones_are_readable_without_agents_home() {
    use std::io::{BufRead, BufReader as StdBufReader, Write};

    let dir = tempfile::tempdir().expect("temp dir");
    let (home, prompts_dir, mut args, _marker) = supervisor_run_fixture(dir.path());
    std::fs::write(dir.path().join("agents-rs/supervisors/alpha/token"), "token-alpha\n").expect("write token");
    let agents_toml = std::fs::read_to_string(dir.path().join("agents-rs/agents.toml")).expect("read agents.toml");
    std::fs::write(
        dir.path().join("agents-rs/agents.toml"),
        format!(
            "{agents_toml}\n[repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\ngate_timeout_minutes = 1\n"
        ),
    )
    .expect("write agents.toml");
    let clone = dir.path().join("projects/team-agents");
    std::fs::create_dir_all(&clone).expect("create clone");
    let capture = dir.path().join("rules.json");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    let fake_agent = bin_dir.join("fake-agent");
    write_executable(
        &fake_agent,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nrules=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --cgroup) cg=\"$2\"; shift 2 ;;\n    --rules) rules=\"$2\"; shift 2 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\nif [ -n \"$cg\" ]; then : > \"$cg/cgroup.procs\"; printf 'populated 0\\n' > \"$cg/cgroup.events\"; fi\ncp \"$rules\" {}\nexec \"$@\"\n",
            capture.display()
        ),
    );
    write_executable(&dir.path().join("fake-claude"), "#!/bin/sh\nexit 7\n");
    args.cgroup_base = Some(fake_cgroup_base(dir.path()));
    let socket = home.supervisor_socket_file();
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut line = String::new();
        StdBufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let request: Request = serde_json::from_str(&line).expect("parse subscribe");
        let subscribed = Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] }));
        for frame in [subscribed, question_frame()] {
            let encoded = serde_json::to_string(&frame).expect("encode frame");
            writeln!(writer, "{encoded}").expect("write frame");
        }
    });
    let error = super::execute_with_agent(&home, &prompts_dir, &args, fake_agent)
        .expect_err("fake CLI exits 7 after the sandboxed run starts");
    daemon.join().expect("fake daemon thread");

    assert!(
        matches!(
            error,
            super::SuperviseError::Loop(super::run::LoopError::Run(super::run::RunFailure::Model(
                super::model::ModelError::Exited(_)
            )))
        ),
        "expected sandboxed fake CLI exit, got {error:?}"
    );
    let rules_text = std::fs::read_to_string(&capture).expect("rules captured");
    let parsed = agent_runtime::sandbox::SandboxRules::parse(&rules_text).expect("valid rules");
    let readable = parsed.readable().expect("supervisor runs must use full sandbox mode");
    let home_root = dir.path().join("agents-rs");
    assert!(
        readable.iter().any(|p| p.as_path() == prompts_dir.as_path()),
        "prompts_dir must be readable: {readable:?}"
    );
    assert!(
        readable.iter().any(|p| p.as_path() == clone.as_path()),
        "configured repository clone must be readable: {readable:?}"
    );
    assert!(
        readable.iter().all(|p| !home_root.starts_with(p.as_path())),
        "no AGENTS_HOME or its ancestor may be readable: {readable:?}"
    );
}

#[test]
fn the_run_reads_the_configured_clones_skills_under_both_names() {
    use std::io::{BufRead, BufReader as StdBufReader, Write};

    let dir = tempfile::tempdir().expect("temp dir");
    let (home, prompts_dir, mut args, _marker) = supervisor_run_fixture(dir.path());
    std::fs::write(dir.path().join("agents-rs/supervisors/alpha/token"), "token-alpha\n").expect("write token");
    let agents_toml = std::fs::read_to_string(dir.path().join("agents-rs/agents.toml")).expect("read agents.toml");
    std::fs::write(
        dir.path().join("agents-rs/agents.toml"),
        format!(
            "{agents_toml}\n[repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\ngate_timeout_minutes = 1\n"
        ),
    )
    .expect("write agents.toml");
    let clone = dir.path().join("projects/team-agents");
    let skills = clone.join("skills/team-agents-supervise");
    std::fs::create_dir_all(&skills).expect("create clone skills");
    std::fs::write(skills.join("SKILL.md"), "# Clone skill\n").expect("write clone skill");
    let report = dir.path().join("state/work/report.txt");
    write_executable(
        &dir.path().join("fake-claude"),
        &format!(
            "#!/bin/sh\nprintf 'CLAUDE=%s\\n' \"$(cat .claude/skills/team-agents-supervise/SKILL.md 2>/dev/null || printf MISSING)\" > {report:?}\nprintf 'AGENTS=%s\\n' \"$(cat .agents/skills/team-agents-supervise/SKILL.md 2>/dev/null || printf MISSING)\" >> {report:?}\nprintf 'SKILLS=%s\\n' \"$(cat skills/team-agents-supervise/SKILL.md 2>/dev/null || printf MISSING)\" >> {report:?}\nexit 7\n",
        ),
    );
    let capture = dir.path().join("rules.json");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    let fake_agent = bin_dir.join("fake-agent");
    write_executable(
        &fake_agent,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nrules=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --cgroup) cg=\"$2\"; shift 2 ;;\n    --rules) rules=\"$2\"; shift 2 ;;\n    --) shift; break ;;\n    *) shift ;;\n  esac\ndone\nif [ -n \"$cg\" ]; then : > \"$cg/cgroup.procs\"; printf 'populated 0\\n' > \"$cg/cgroup.events\"; fi\ncp \"$rules\" {}\nexec \"$@\"\n",
            capture.display()
        ),
    );
    args.cgroup_base = Some(fake_cgroup_base(dir.path()));
    let socket = home.supervisor_socket_file();
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut line = String::new();
        StdBufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let request: Request = serde_json::from_str(&line).expect("parse subscribe");
        let subscribed = Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] }));
        for frame in [subscribed, question_frame()] {
            let encoded = serde_json::to_string(&frame).expect("encode frame");
            writeln!(writer, "{encoded}").expect("write frame");
        }
    });
    let error = super::execute_with_agent(&home, &prompts_dir, &args, fake_agent)
        .expect_err("fake CLI exits 7 after reading its skills");
    daemon.join().expect("fake daemon thread");

    assert!(
        matches!(
            error,
            super::SuperviseError::Loop(super::run::LoopError::Run(super::run::RunFailure::Model(
                super::model::ModelError::Exited(_)
            )))
        ),
        "expected sandboxed fake CLI exit, got {error:?}"
    );
    let report = std::fs::read_to_string(&report).expect("fake CLI wrote its report");
    for name in ["CLAUDE", "AGENTS", "SKILLS"] {
        assert!(
            report.contains(&format!("{name}=# Clone skill")),
            "the run must read the configured clone's skill as {name}: {report:?}"
        );
    }
    let rules_text = std::fs::read_to_string(&capture).expect("rules captured");
    let parsed = agent_runtime::sandbox::SandboxRules::parse(&rules_text).expect("valid rules");
    let readable = parsed.readable().expect("supervisor runs must use full sandbox mode");
    assert!(
        readable.iter().any(|p| p.as_path() == clone.join("skills").as_path()),
        "the configured clone's skills directory must be readable: {readable:?}"
    );
}

#[test]
fn a_prompt_dir_inside_agents_home_does_not_grant_agents_home() {
    use std::io::{BufRead, BufReader as StdBufReader, Write};

    let dir = tempfile::tempdir().expect("temp dir");
    let (home, _unused_prompts, mut args, _marker) = supervisor_run_fixture(dir.path());
    let home_root = dir.path().join("agents-rs");
    let prompts_dir = home_root.join("prompts");
    std::fs::create_dir_all(prompts_dir.join("supervisor")).expect("prompts dir");
    std::fs::write(
        prompts_dir.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");
    std::fs::create_dir_all(home_root.join("supervision/documents")).expect("documents dir");
    std::fs::write(home_root.join("secrets.toml"), "secret-token\n").expect("write secrets");
    std::fs::write(home_root.join("supervisors/alpha/token"), "token-alpha\n").expect("write token");
    let report = dir.path().join("state/work/report.txt");
    let real_agent = agent_binary();
    // build_sandbox_rules grants each binary's parent directory as readable; the temp root is an ancestor
    // of AGENTS_HOME, which supervisor_rules refuses, so the fake CLI and wrapper live in a sibling bin/.
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    let fake_cli = bin_dir.join("fake-claude");
    write_executable(
        &fake_cli,
        &format!(
            "#!/bin/sh\nset -eu\nif cat {secrets:?} >/dev/null 2>&1; then printf 'SECRET=READ\\n' > {report:?}; else printf 'SECRET=DENIED\\n' > {report:?}; fi\nexit 9\n",
            secrets = home_root.join("secrets.toml"),
            report = report,
        ),
    );
    let old_cli = format!("{:?}", dir.path().join("fake-claude").to_string_lossy().into_owned());
    let new_cli = format!("{:?}", fake_cli.to_string_lossy().into_owned());
    let agents_toml = std::fs::read_to_string(home_root.join("agents.toml"))
        .expect("read agents.toml")
        .replace(&old_cli, &new_cli);
    std::fs::write(home_root.join("agents.toml"), agents_toml).expect("write agents.toml");
    args.cgroup_base = Some(fake_cgroup_base(dir.path()));
    let wrapper_agent = bin_dir.join("fake-agent");
    write_executable(
        &wrapper_agent,
        &format!(
            "#!/bin/sh\nset -eu\ncg=\"\"\nprev=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"--cgroup\" ]; then cg=\"$arg\"; fi\n  prev=\"$arg\"\ndone\nif [ -n \"$cg\" ]; then : > \"$cg/cgroup.procs\"; fi\nexec \"{}\" \"$@\"\n",
            real_agent.display()
        ),
    );
    let socket = home.supervisor_socket_file();
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut line = String::new();
        StdBufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let request: Request = serde_json::from_str(&line).expect("parse subscribe");
        let subscribed = Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] }));
        for frame in [subscribed, question_frame()] {
            let encoded = serde_json::to_string(&frame).expect("encode frame");
            writeln!(writer, "{encoded}").expect("write frame");
        }
    });
    let error = super::execute_with_agent(&home, &prompts_dir, &args, wrapper_agent)
        .expect_err("fake CLI exits 9 after the sandboxed run starts");
    daemon.join().expect("fake daemon thread");

    assert!(
        matches!(
            error,
            super::SuperviseError::Loop(super::run::LoopError::Run(super::run::RunFailure::Model(
                super::model::ModelError::Exited(_)
            )))
        ),
        "expected sandboxed fake CLI exit, got {error:?}"
    );
    let rules_text = std::fs::read_to_string(dir.path().join("state/.run/sandbox-rules.json")).expect("rules written");
    let parsed = agent_runtime::sandbox::SandboxRules::parse(&rules_text).expect("valid rules");
    let readable = parsed.readable().expect("supervisor runs must use full sandbox mode");
    assert!(
        readable.iter().all(|p| !home_root.starts_with(p.as_path())),
        "no AGENTS_HOME or its ancestor may be readable: {readable:?}"
    );
    assert!(
        readable.iter().all(|p| p.as_path() != prompts_dir.as_path()),
        "prompts inside AGENTS_HOME must not be readable: {readable:?}"
    );
    if matches!(
        agent_runtime::sandbox::probe_kernel(),
        agent_runtime::sandbox::KernelSupport::Landlock(_)
    ) {
        let body = std::fs::read_to_string(&report).expect("fake CLI wrote its report");
        assert!(
            body.contains("SECRET=DENIED"),
            "Landlock must deny reading AGENTS_HOME/secrets.toml: {body:?}"
        );
    }
}

#[test]
fn a_cgroup_setup_failure_refuses_the_supervisor_run() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (home, prompts_dir, args, marker) = supervisor_run_fixture(dir.path());
    let base = dir.path().join("empty-cgroup");
    std::fs::create_dir_all(&base).expect("empty cgroup base");
    let error = super::execute_with_agent_and_cgroup_base(
        &home,
        &prompts_dir,
        &args,
        dir.path().join("unused-agent"),
        Ok(base),
    )
    .expect_err("a failed cgroup setup must refuse the run");

    assert!(matches!(&error, super::SuperviseError::Cgroup(_)));
    let message = error.to_string();
    assert!(message.contains("cgroup tree"), "message names the cause: {message:?}");
    assert!(
        message.contains("writable /sys/fs/cgroup"),
        "message names the fix: {message:?}"
    );
    assert!(
        message.contains("cgroupns=private"),
        "message names the quadlet fix: {message:?}"
    );
    assert!(!marker.exists(), "the model run must not start without a cgroup");
}

/// Returns the `wake.md` line that names `needle`.
fn wake_line<'a>(wake: &'a str, needle: &str) -> &'a str {
    wake.lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("wake.md must list {needle}: {wake:?}"))
}

/// A tracing layer that counts warning events.
#[derive(Clone, Default)]
struct WarningCount(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl WarningCount {
    /// The number of warnings recorded so far.
    fn count(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarningCount {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// A `RunLayout` for document tests with no project documents unless given.
fn document_layout(
    work_dir: PathBuf,
    skills_dir: PathBuf,
    documents_dir: PathBuf,
    supervisor_documents: &[&str],
    project_documents: Vec<super::documents::ProjectDocuments>,
) -> super::model::RunLayout {
    super::model::RunLayout {
        work_dir,
        skills_dir,
        documents_dir,
        supervisor_documents: supervisor_documents
            .iter()
            .map(|name| name.parse().expect("valid supervisor document path"))
            .collect(),
        project_documents,
    }
}

#[test]
fn the_documents_directory_is_listed_with_goals_first() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    let goals_body = "# Goals\n\nbody\n";
    std::fs::write(documents_dir.join("agenda.md"), "# Agenda\n\nbody\n").expect("agenda");
    std::fs::write(documents_dir.join("roadmap.md"), "# Roadmap\n\nbody\n").expect("roadmap");
    std::fs::write(documents_dir.join("goals.md"), goals_body).expect("goals");
    std::fs::write(documents_dir.join("alpha-duties.md"), "# Duties\n\nbody\n").expect("duties");
    std::fs::write(documents_dir.join("notes.txt"), "not a document\n").expect("txt");
    let big_body = format!("# Big\n\n{}\n", "x".repeat(256 * 1024));
    std::fs::write(documents_dir.join("big.md"), &big_body).expect("big document");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &["alpha-duties.md"], Vec::new());

    let wake_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("prepare the run");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");

    let goals_at = wake
        .lines()
        .position(|line| line.contains("documents/goals.md"))
        .expect("goals listed");
    let agenda_at = wake
        .lines()
        .position(|line| line.contains("documents/agenda.md"))
        .expect("agenda listed");
    let roadmap_at = wake
        .lines()
        .position(|line| line.contains("documents/roadmap.md"))
        .expect("roadmap listed");
    assert!(goals_at < agenda_at, "goals.md must be listed before agenda.md: {wake}");
    assert!(goals_at < roadmap_at, "goals.md must be listed first: {wake}");
    let goals = wake_line(&wake, "documents/goals.md");
    assert!(goals.contains("Goals"), "first heading must be listed: {goals}");
    assert!(
        goals.contains(&goals_body.len().to_string()),
        "size must be listed: {goals}"
    );
    assert!(wake_line(&wake, "documents/roadmap.md").contains("Roadmap"));
    let duties = wake_line(&wake, "documents/alpha-duties.md");
    assert!(
        duties.contains("Duties"),
        "supervisor document must be listed: {duties}"
    );
    assert!(!wake.contains("notes.txt"), "only Markdown files are listed: {wake}");
    let big = wake_line(&wake, "documents/big.md");
    assert!(big.contains("Big"), "first heading must be listed: {big}");
    assert!(
        big.contains("256 KiB"),
        "oversized document must carry a warning: {big}"
    );
    assert!(big.contains(&big_body.len().to_string()), "size must be listed: {big}");
}

#[test]
fn a_projects_documents_come_from_its_clone() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home_root = dir.path().join("agents-rs");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = home_root.join("supervision/documents");
    let clone = dir.path().join("projects/example");
    for path in [
        home_root.join("rules"),
        documents_dir.clone(),
        skills_dir.clone(),
        clone.join("docs"),
    ] {
        std::fs::create_dir_all(&path).expect("create test dir");
    }
    let roadmap = "# Clone Roadmap\n\nplan\n";
    let goals = "# Clone Goals\n\nwin\n";
    std::fs::write(clone.join("Roadmap.md"), roadmap).expect("roadmap");
    std::fs::write(clone.join("docs/goals.md"), goals).expect("goals");
    std::fs::write(
        home_root.join("agents.toml"),
        "[agents.normal]\ncli = \"codex\"\n[investigators.inv]\ncli = \"claude\"\n[tiers]\nnormal = [\"normal\"]\n\
         [control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
         [supervisors.alpha]\ncli = \"claude\"\n",
    )
    .expect("agents.toml");
    std::fs::write(
        home_root.join("rules/example.toml"),
        "[repo]\nsupervisor_documents = [\"Roadmap.md\", \"docs/goals.md\"]\n",
    )
    .expect("rules file");
    let abs_home =
        agent_core::config::AbsolutePath::try_from(home_root.to_string_lossy().into_owned()).expect("absolute home");
    let home = agent_runtime::store::Home::new(&abs_home);
    let config = agent_runtime::settings::Settings::load_home_config_sync(&home)
        .expect("read config")
        .expect("config exists");
    let projects = super::project_documents(&home, &config);
    assert_eq!(projects.len(), 1, "one repository lists documents: {projects:?}");
    assert_eq!(projects[0].repo.as_str(), "example");
    assert_eq!(projects[0].clone_dir, clone);
    let layout = document_layout(work_dir, skills_dir, documents_dir, &[], projects);

    let wake_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("prepare the run");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");

    let roadmap_path = clone.join("Roadmap.md");
    let roadmap_line = wake_line(&wake, &roadmap_path.display().to_string());
    assert!(
        roadmap_line.contains("Clone Roadmap"),
        "clone heading must be listed: {roadmap_line}"
    );
    assert!(
        roadmap_line.contains(&roadmap.len().to_string()),
        "clone size must be listed: {roadmap_line}"
    );
    let goals_path = clone.join("docs/goals.md");
    let goals_line = wake_line(&wake, &goals_path.display().to_string());
    assert!(
        goals_line.contains("Clone Goals"),
        "clone heading must be listed: {goals_line}"
    );
    assert!(
        goals_line.contains(&goals.len().to_string()),
        "clone size must be listed: {goals_line}"
    );
}

#[test]
fn a_changed_document_is_marked_and_an_unchanged_one_is_not() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    std::fs::write(documents_dir.join("goals.md"), "# Goals\nv1\n").expect("goals");
    std::fs::write(documents_dir.join("roadmap.md"), "# Roadmap\nv1\n").expect("roadmap");
    let layout = document_layout(work_dir, skills_dir, documents_dir.clone(), &[], Vec::new());

    let first_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("first run");
    let first = std::fs::read_to_string(&first_path).expect("read first wake");
    assert!(wake_line(&first, "documents/goals.md").contains("changed"));
    assert!(wake_line(&first, "documents/roadmap.md").contains("changed"));

    let second_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("second run");
    let second = std::fs::read_to_string(&second_path).expect("read second wake");
    assert!(!wake_line(&second, "documents/goals.md").contains("changed"));
    assert!(!wake_line(&second, "documents/roadmap.md").contains("changed"));

    std::fs::write(documents_dir.join("roadmap.md"), "# Roadmap\nv2\n").expect("change roadmap");
    let third_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("third run");
    let third = std::fs::read_to_string(&third_path).expect("read third wake");
    assert!(!wake_line(&third, "documents/goals.md").contains("changed"));
    assert!(wake_line(&third, "documents/roadmap.md").contains("changed"));
}

#[test]
fn a_missing_document_is_named_not_fatal() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &["alpha-duties.md"], Vec::new());

    let wake_path =
        super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("a missing document is not fatal");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let missing = wake_line(&wake, "documents/alpha-duties.md");
    assert!(
        missing.contains("missing"),
        "missing document must be named as missing: {missing}"
    );

    let second_path =
        super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("a missing document stays non-fatal");
    let second = std::fs::read_to_string(second_path).expect("read second wake.md");
    assert!(wake_line(&second, "documents/alpha-duties.md").contains("missing"));
}

#[test]
fn a_missing_document_is_logged_once() {
    use tracing_subscriber::prelude::*;
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &["alpha-duties.md"], Vec::new());
    agent_runtime::history::ensure_scoped_callsites();
    let warnings = WarningCount::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));
    super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("first missing run");
    super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("second missing run");

    assert_eq!(warnings.count(), 1, "a missing document must be logged once");
}

#[test]
fn a_non_regular_document_is_named_not_fatal() {
    use tracing_subscriber::prelude::*;
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(documents_dir.join("sub")).expect("document directory");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &["sub"], Vec::new());
    agent_runtime::history::ensure_scoped_callsites();
    let warnings = WarningCount::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));

    let wake_path =
        super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("a directory document is not fatal");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let line = wake_line(&wake, "documents/sub");
    assert!(
        line.contains("not a regular file"),
        "a directory document must be named as not a regular file: {line}"
    );
    super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("second run stays non-fatal");
    assert_eq!(warnings.count(), 1, "a non-regular document must be logged once");
}

#[test]
fn an_unreadable_document_is_named_not_fatal() {
    use tracing_subscriber::prelude::*;
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    let secret = documents_dir.join("secret.md");
    std::fs::write(&secret, "# Secret\n").expect("write secret");
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).expect("chmod secret");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &[], Vec::new());
    agent_runtime::history::ensure_scoped_callsites();
    let warnings = WarningCount::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));

    let wake_path =
        super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("an unreadable document is not fatal");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let line = wake_line(&wake, "documents/secret.md");
    assert!(
        line.contains("unreadable"),
        "an unreadable document must be named: {line}"
    );
    assert!(
        !line.contains("missing"),
        "an unreadable document is not missing: {line}"
    );
    super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("second run stays non-fatal");
    assert_eq!(warnings.count(), 1, "an unreadable document must be logged once");
}

#[test]
fn a_document_symlink_outside_its_directory_is_not_read() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    let clone_dir = dir.path().join("projects/example");
    let outside = dir.path().join("outside");
    for path in [&skills_dir, &documents_dir, &clone_dir, &outside] {
        std::fs::create_dir_all(path).expect("create test dir");
    }
    let sentinel = outside.join("sentinel.md");
    std::fs::write(&sentinel, "# Secret Sentinel\n\nnot for the supervisor\n").expect("sentinel");
    std::os::unix::fs::symlink(&sentinel, clone_dir.join("escape.md")).expect("escape link");
    std::os::unix::fs::symlink("/dev/zero", clone_dir.join("zero.md")).expect("zero link");
    std::os::unix::fs::symlink(&sentinel, documents_dir.join("evil.md")).expect("shared link");
    let projects = vec![super::documents::ProjectDocuments {
        repo: "example".parse().expect("repo name"),
        clone_dir,
        documents: vec!["escape.md".parse().expect("path"), "zero.md".parse().expect("path")],
    }];
    let layout = document_layout(work_dir, skills_dir, documents_dir, &[], projects);

    let wake_path =
        super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("symlinked documents are not fatal");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    assert!(
        !wake.contains("Secret Sentinel"),
        "an external document must not be read: {wake}"
    );
    for needle in ["escape.md", "zero.md", "evil.md"] {
        let line = wake_line(&wake, needle);
        assert!(
            line.contains("not a regular file"),
            "a symlinked document must be named as not a regular file: {line}"
        );
    }
}

#[test]
fn a_heading_late_in_the_document_is_found() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    let late = format!("{}# Late Heading\n", "\n".repeat(8192));
    std::fs::write(documents_dir.join("late.md"), late).expect("late document");
    let after_hash = format!("{}# After Hash Cap\n", "\n".repeat(256 * 1024 + 10));
    std::fs::write(documents_dir.join("huge.md"), after_hash).expect("huge document");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &[], Vec::new());

    let wake_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("prepare the run");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let late_line = wake_line(&wake, "documents/late.md");
    assert!(
        late_line.contains("Late Heading"),
        "a heading after 8 KiB must be found: {late_line}"
    );
    let huge_line = wake_line(&wake, "documents/huge.md");
    assert!(
        huge_line.contains("After Hash Cap"),
        "a heading past the hash prefix must be found: {huge_line}"
    );
}

#[test]
fn a_heading_past_the_search_bound_is_not_read() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    let beyond = format!("{}# Beyond Search Bound\n", "\n".repeat(4 * 1024 * 1024 + 10));
    std::fs::write(documents_dir.join("endless.md"), beyond).expect("endless document");
    let layout = document_layout(work_dir, skills_dir, documents_dir, &[], Vec::new());

    let wake_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("prepare the run");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let line = wake_line(&wake, "documents/endless.md");
    assert!(
        line.contains("(no heading)"),
        "a heading past the search bound must not be listed: {line}"
    );
}

#[test]
fn a_failed_preparation_keeps_the_changed_mark() {
    let dir = tempfile::tempdir().expect("temp dir");
    let work_dir = dir.path().join("state/work");
    let skills_dir = dir.path().join("repo/skills");
    let documents_dir = dir.path().join("supervision/documents");
    std::fs::create_dir_all(&skills_dir).expect("skills dir");
    std::fs::create_dir_all(&documents_dir).expect("documents dir");
    std::fs::create_dir_all(work_dir.join("wake.md")).expect("obstruct wake.md");
    std::fs::write(documents_dir.join("goals.md"), "# Goals\nv1\n").expect("goals");
    let layout = document_layout(work_dir.clone(), skills_dir, documents_dir, &[], Vec::new());

    let failed = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]);
    assert!(
        matches!(failed, Err(super::model::ModelError::Io("write wake.md", _, _))),
        "obstructed wake.md must fail preparation: {failed:?}"
    );
    std::fs::remove_dir(work_dir.join("wake.md")).expect("remove obstruction");
    let wake_path = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick]).expect("retry preparation");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let line = wake_line(&wake, "documents/goals.md");
    assert!(
        line.contains("changed"),
        "a failed preparation must not consume the changed mark: {line}"
    );
}

#[tokio::test]
async fn a_failed_launch_keeps_the_changed_mark() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/bin/sh\nexit 0\n",
        std::time::Duration::from_secs(30),
    );
    std::fs::write(config.layout.documents_dir.join("goals.md"), "# Goals\nv1\n").expect("goals");
    let wake_path = config.layout.work_dir.join("wake.md");
    let mut failing = config.clone();
    failing.agent_bin = dir.path().join("missing-agent");

    let error = super::model::SandboxedModelRun::new(failing)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a missing agent binary must fail the launch");
    assert!(
        matches!(error, super::model::ModelError::Io("spawn sandbox-exec", _, _)),
        "expected a spawn failure, got {error:?}"
    );
    super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect("retry launches");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let line = wake_line(&wake, "documents/goals.md");
    assert!(
        line.contains("changed"),
        "a failed launch must not consume the changed mark: {line}"
    );
}

#[tokio::test]
async fn a_wrapper_failure_before_the_cli_keeps_the_changed_mark() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        "#!/bin/sh\nexit 0\n",
        std::time::Duration::from_secs(30),
    );
    std::fs::write(config.layout.documents_dir.join("goals.md"), "# Goals\nv1\n").expect("goals");
    let wake_path = config.layout.work_dir.join("wake.md");
    let wrapper_failure = dir.path().join("bin/failing-sandbox-exec");
    write_executable(&wrapper_failure, "#!/bin/sh\nexit 3\n");
    let mut failing = config.clone();
    failing.agent_bin = wrapper_failure;

    let error = super::model::SandboxedModelRun::new(failing)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a sandbox-exec failure before the CLI must fail the launch");
    assert!(
        matches!(&error, super::model::ModelError::Exited(status) if status.code() == Some(3)),
        "expected the wrapper's exit status, got {error:?}"
    );
    super::model::SandboxedModelRun::new(config)
        .run_once(&[WakeEvent::Tick])
        .await
        .expect("retry launches");
    let wake = std::fs::read_to_string(wake_path).expect("read wake.md");
    let line = wake_line(&wake, "documents/goals.md");
    assert!(
        line.contains("changed"),
        "a sandbox-exec failure before the CLI must not consume the changed mark: {line}"
    );
}

#[tokio::test]
async fn a_failed_state_save_after_a_successful_run_returns_the_error_and_kills_the_cgroup() {
    let dir = tempfile::tempdir().expect("temp dir");
    let base = dir.path().join("cg");
    let tree = fake_cgroup_tree(
        &base,
        RunLimits {
            memory_max_mib: 64,
            cpu_percent: 0,
            tasks_max: 32,
        },
    );
    let cgroup_capture = dir.path().join("cgroup.txt");
    let state_path = dir.path().join("state/document-hashes.json");
    let mut config = sandboxed_config(
        dir.path(),
        agent_core::kinds::CliKind::Claude,
        claude_account_env(&dir.path().join("account")),
        &format!(
            "#!/bin/sh\nset -eu\nrm -f {} && mkdir {} && exit 0\n",
            state_path.display(),
            state_path.display()
        ),
        std::time::Duration::from_secs(30),
    );
    config.agent_bin = cgroup_fake_agent(&dir.path().join("bin"), &cgroup_capture);

    let error = super::model::SandboxedModelRun::new(config)
        .with_cgroup_tree(Some(tree))
        .run_once(&[WakeEvent::Tick])
        .await
        .expect_err("a failed state save must fail the run");
    assert!(
        matches!(
            &error,
            super::model::ModelError::Io("replace document hashes", path, _) if *path == state_path
        ),
        "expected a document hash save error, got {error:?}"
    );
    let cg = PathBuf::from(
        std::fs::read_to_string(&cgroup_capture)
            .expect("cgroup path captured")
            .trim(),
    );
    assert_eq!(
        std::fs::read_to_string(cg.join("cgroup.kill")).expect("cgroup.kill"),
        "1\n"
    );
}

#[test]
fn document_hash_state_errors_carry_the_path_and_cause() {
    let cases = [
        ("{ not json", serde_json::error::Category::Syntax),
        (r#"{"hashes": [], "missing": []}"#, serde_json::error::Category::Data),
        (r#"{"hashes": {}, "missing": {}}"#, serde_json::error::Category::Data),
        (
            r#"{"hashes": {"documents/goals.md": 7}, "missing": []}"#,
            serde_json::error::Category::Data,
        ),
    ];
    for (content, expected) in cases {
        let dir = tempfile::tempdir().expect("temp dir");
        let state_dir = dir.path().join("state");
        let work_dir = state_dir.join("work");
        let skills_dir = dir.path().join("repo/skills");
        let documents_dir = dir.path().join("supervision/documents");
        std::fs::create_dir_all(&skills_dir).expect("skills dir");
        std::fs::create_dir_all(&documents_dir).expect("documents dir");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let state_path = state_dir.join("document-hashes.json");
        std::fs::write(&state_path, content).expect("write state");
        let layout = document_layout(work_dir, skills_dir, documents_dir, &[], Vec::new());

        let error = super::model::prepare_work_dir(&layout, &[WakeEvent::Tick])
            .expect_err("invalid document hash state must fail preparation");
        match error {
            super::model::ModelError::DocumentState { path, source } => {
                assert_eq!(path, state_path, "the error must name the state file");
                assert_eq!(source.classify(), expected, "the cause must be kept for {content:?}");
                assert!(source.line() >= 1, "the cause must carry its location for {content:?}");
            }
            other => panic!("expected a document state error for {content:?}, got {other:?}"),
        }
    }
}

mod polling;
mod room_context_failure;
mod room_turns;

// Rule: a supervisor's model run can read the hostctl.toml that `agent supervise` was started with, so `agent hostctl
// --config FILE` works inside the run; the file alone is granted, not the state volume around it (#1282).
#[test]
fn a_supervisor_run_can_read_its_hostctl_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home_root = dir.path().join("agents-home");
    std::fs::create_dir_all(home_root.join("rules")).expect("home");
    std::fs::write(
        home_root.join("agents.toml"),
        "[agents.normal]\ncli = \"codex\"\n[investigators.inv]\ncli = \"claude\"\n[tiers]\nnormal = [\"normal\"]\n\
         [control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
         [supervisors.alpha]\ncli = \"claude\"\n",
    )
    .expect("agents.toml");
    let abs_home =
        agent_core::config::AbsolutePath::try_from(home_root.to_string_lossy().into_owned()).expect("absolute home");
    let home = agent_runtime::store::Home::new(&abs_home);
    let config = agent_runtime::settings::Settings::load_home_config_sync(&home)
        .expect("read config")
        .expect("config exists");
    let state = dir.path().join("state");
    let hostctl = state.join("hostctl.toml");
    let prompts = dir.path().join("prompts");
    let projects = dir.path().join("projects");

    let mounts = super::readable_mounts(&home, &prompts, Some(&projects), &config, &hostctl);

    assert!(
        mounts.contains(&hostctl),
        "the hostctl file must be readable: {mounts:?}"
    );
    assert!(
        !mounts.contains(&state),
        "the state volume around it is not granted: {mounts:?}"
    );
    for entry in ["agents.toml", "tasks", "records", "notifications", "rules", "worktrees"] {
        assert!(
            mounts.contains(&home_root.join(entry)),
            "{entry} stays readable: {mounts:?}"
        );
    }
    assert!(mounts.contains(&prompts), "the prompts stay readable: {mounts:?}");
    assert!(
        mounts.contains(&projects.join("example")),
        "the clone stays readable: {mounts:?}"
    );
}

/// Accepts every connection on `socket` and records the token of its request. The first time, it writes `new_token`
/// into `token_file`, as a restarted daemon does; each connection gets a subscription answer and is closed.
fn serve_recording_tokens(
    socket: &Path,
    token_file: PathBuf,
    new_token: &'static str,
    tokens: Arc<std::sync::Mutex<Vec<String>>>,
) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket).expect("bind the fake socket");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read, mut write) = stream.into_split();
            let Ok(Some(line)) = BufReader::new(read).lines().next_line().await else {
                continue;
            };
            let request: Request = serde_json::from_str(&line).expect("a request");
            let presented = request
                .token
                .as_ref()
                .map(|token| token.expose().to_owned())
                .unwrap_or_default();
            let first = {
                let mut seen = tokens.lock().expect("the tokens lock");
                seen.push(presented);
                seen.len() == 1
            };
            if first {
                std::fs::write(&token_file, new_token).expect("rewrite the token file");
            }
            send_frame(
                &mut write,
                &Frame::Response(Response::ok(request.id, Reply::Subscribed { teams: vec![] })),
            )
            .await;
        }
    })
}

#[tokio::test(start_paused = true)]
async fn after_a_daemon_restart_the_subscription_presents_the_new_token() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("supervisor.sock");
    std::fs::write(dir.path().join("token"), "token-old\n").expect("write the token file");
    let tokens = Arc::new(std::sync::Mutex::new(Vec::new()));
    let daemon = serve_recording_tokens(&socket, dir.path().join("token"), "token-new\n", Arc::clone(&tokens));
    let sources = super::run::Sources {
        socket,
        token: ControlToken::new("token-old".to_owned()),
        token_dir: Some(dir.path().to_path_buf()),
        notifications: dir.path().join("notifications"),
    };
    let looping = super::run::supervise_with_host(
        sources,
        limits(),
        None,
        Arc::new(RecordingRunner::default()),
        Arc::new(SilentDaemonHost::default()),
        super::run::Revive::Denied,
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_mins(3), looping).await;
    daemon.abort();

    assert!(outcome.is_err(), "the loop goes on while the daemon answers");
    let seen = tokens.lock().expect("the tokens lock").clone();
    assert_eq!(seen.first().map(String::as_str), Some("token-old"), "{seen:?}");
    assert_eq!(seen.last().map(String::as_str), Some("token-new"), "{seen:?}");
}
