//! `agent hostctl status` and `agent hostctl serve` as processes: they read `hostctl.toml`, ask the daemon of the
//! `agents_home` it names, and print or send what it says. The daemon is a fake that speaks the control protocol on the
//! daemon's socket.

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::Obligation;
use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::protocol::{Command, Frame, Reply, Request, Response, Versions};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command as ProcessCommand};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// The task of the run that blocks a restart in the fixture.
const TASK: &str = "task-20261111-153001-k3x9";

/// The round whose gate the harness owes in the fixture.
const ROUND: &str = "round-20261111-153001-q1w2";

/// The configuration of the fixture: every key, with the socket and the `AGENTS_HOME` in `dir`.
fn configuration(dir: &Path, agents_home: &Path) -> String {
    format!(
        "socket = {socket:?}\n\
         agents_home = {home:?}\n\
         units = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\n\
         build = [\"true\"]\n\
         notify = [\"true\"]\n\
         wait_minutes = 240\n\
         restarts_per_hour = 4\n\
         allow_force = false\n",
        socket = dir.join("hostctl.sock").to_string_lossy().into_owned(),
        home = agents_home.to_string_lossy().into_owned(),
    )
}

/// The versions the fake daemon reports.
fn versions() -> Versions {
    Versions {
        agent: "1.2.3".to_owned(),
        agent_core: "1.2.4".to_owned(),
        agent_runtime: "1.2.5".to_owned(),
        agent_web: "1.2.6".to_owned(),
    }
}

/// What the fake daemon answers to one command: the versions with a status request, the blockers with a restart check.
fn answer(request: &Request, blockers: &[RestartBlocker]) -> Result<Response, TestError> {
    match &request.command {
        Command::Status(_) => {
            let mut response = Response::ok(request.id, Reply::Teams { teams: vec![] });
            response.daemon_versions = Some(versions());
            Ok(response)
        }
        Command::RestartCheck => Ok(Response::ok(
            request.id,
            Reply::RestartCheck {
                blockers: blockers.to_vec(),
            },
        )),
        Command::DrainForRestart { .. } => Ok(Response::ok(
            request.id,
            Reply::DrainForRestart {
                until: agent_core::state::Timestamp::EPOCH,
            },
        )),
        other => Err(format!("the fake daemon was not asked for this command: {other:?}").into()),
    }
}

/// Serves the control protocol on `listener` until the task is aborted: every line is one request, answered in the
/// format the request asks for.
async fn serve(listener: UnixListener, blockers: Vec<RestartBlocker>) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) if client_is_gone(&error) => break,
                Err(error) => return Err(error.into()),
            };
            let (request, format) = Request::from_line_negotiated(&line)
                .map_err(|error| format!("the fake daemon cannot read a request: {error}"))?;
            let response = answer(&request, &blockers)?;
            let text = Frame::Response(response).to_line_for(format)?;
            match writer.write_all(text.as_bytes()).await {
                Ok(()) => {}
                Err(error) if client_is_gone(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Whether an I/O error says that the client left the connection: the connection ends, the daemon goes on serving.
fn client_is_gone(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

/// What the fake daemon of a fixture answers.
enum Fake {
    /// No daemon: the socket is not bound.
    Silent,
    /// A daemon that answers the versions and the `blockers` of a restart.
    Answers(Vec<RestartBlocker>),
    /// A daemon that answers the status request with `status` and the restart check with `restart`, whatever the
    /// request is: replies that a client does not expect.
    Replies {
        /// The reply to the status request.
        status: Box<Reply>,
        /// The reply to the restart check.
        restart: Box<Reply>,
    },
}

/// Serves the control protocol on `listener` with `status` as the reply to a status request and `restart` as the
/// reply to a restart check, until the task is aborted.
async fn serve_replies(listener: UnixListener, status: Reply, restart: Reply) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            let (request, format) = Request::from_line_negotiated(&line)
                .map_err(|error| format!("the fake daemon cannot read a request: {error}"))?;
            let reply = match &request.command {
                Command::Status(_) => status.clone(),
                Command::RestartCheck => restart.clone(),
                Command::DrainForRestart { .. } => Reply::DrainForRestart {
                    until: agent_core::state::Timestamp::EPOCH,
                },
                other => return Err(format!("the fake daemon was not asked for this command: {other:?}").into()),
            };
            let text = Frame::Response(Response::ok(request.id, reply)).to_line_for(format)?;
            writer.write_all(text.as_bytes()).await?;
        }
    }
}

/// Stops the fake daemon and waits for it. Only the cancellation that this stop causes is accepted: a fake daemon that
/// ended on its own with an error, or panicked, fails the test even when the client has already answered.
async fn stop(server: JoinHandle<Result<(), TestError>>) -> Result<(), TestError> {
    server.abort();
    match server.await {
        Ok(result) => result,
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Runs `agent hostctl status --config` against the fake daemon `fake` in a fresh fixture, and returns the exit code and
/// the standard output.
async fn status_with(fake: Fake) -> Result<(Option<i32>, String), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&root, &home))?;
    let server = match fake {
        Fake::Silent => None,
        Fake::Answers(blockers) => {
            let listener = UnixListener::bind(home.join("agent.sock"))?;
            Some(tokio::spawn(serve(listener, blockers)))
        }
        Fake::Replies { status, restart } => {
            let listener = UnixListener::bind(home.join("agent.sock"))?;
            Some(tokio::spawn(serve_replies(listener, *status, *restart)))
        }
    };
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .arg("status")
        .arg("--config")
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true);
    let output = tokio::time::timeout(IO_TIMEOUT, command.output()).await;
    if let Some(server) = server {
        stop(server).await?;
    }
    let output = output??;
    Ok((output.status.code(), String::from_utf8(output.stdout)?))
}

/// Runs `agent hostctl status --config` against a fake daemon that answers `blockers` (or none is started when
/// `answering` is false), and returns the exit code and the standard output.
async fn status_against(answering: bool, blockers: Vec<RestartBlocker>) -> Result<(Option<i32>, String), TestError> {
    status_with(if answering {
        Fake::Answers(blockers)
    } else {
        Fake::Silent
    })
    .await
}

#[tokio::test]
async fn status_reports_a_daemon_that_does_not_answer() -> Result<(), TestError> {
    let (code, stdout) = status_against(false, vec![]).await?;
    assert_eq!(code, Some(1));
    assert!(stdout.starts_with("daemon does not answer"), "stdout was {stdout:?}");
    Ok(())
}

#[tokio::test]
async fn status_reports_the_versions_and_nothing_to_cut() -> Result<(), TestError> {
    let (code, stdout) = status_against(true, vec![]).await?;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        "daemon answers: agent 1.2.3 · agent-core 1.2.4 · agent-runtime 1.2.5 · agent-web 1.2.6\nnothing would be cut\n"
    );
    Ok(())
}

#[tokio::test]
async fn status_lists_the_blockers_of_a_restart() -> Result<(), TestError> {
    let blockers = vec![
        RestartBlocker::Run { task: TASK.parse()? },
        RestartBlocker::Harness {
            round: ROUND.parse()?,
            obligation: Obligation::Gate,
        },
    ];
    let (code, stdout) = status_against(true, blockers).await?;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        format!(
            "daemon answers: agent 1.2.3 · agent-core 1.2.4 · agent-runtime 1.2.5 · agent-web 1.2.6\n\
             {TASK}  a run is in progress\n\
             {ROUND}  the harness owes a gate\n"
        )
    );
    Ok(())
}

#[tokio::test]
async fn status_refuses_a_missing_configuration() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let missing: PathBuf = root.join("missing.toml");
    let output = tokio::time::timeout(
        IO_TIMEOUT,
        ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
            .arg("hostctl")
            .arg("status")
            .arg("--config")
            .arg(&missing)
            .current_dir(&root)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    Ok(())
}

#[tokio::test]
async fn status_refuses_a_daemon_that_answers_the_status_with_another_reply() -> Result<(), TestError> {
    let fake = Fake::Replies {
        status: Box::new(Reply::RestartCheck { blockers: vec![] }),
        restart: Box::new(Reply::RestartCheck { blockers: vec![] }),
    };
    let (code, stdout) = status_with(fake).await?;
    assert_eq!(code, Some(1));
    assert!(stdout.starts_with("daemon does not answer"), "stdout was {stdout:?}");
    assert!(
        stdout.contains("the daemon answered with restart_check"),
        "stdout was {stdout:?}"
    );
    Ok(())
}

#[tokio::test]
async fn status_refuses_a_daemon_that_answers_the_restart_check_with_another_reply() -> Result<(), TestError> {
    let fake = Fake::Replies {
        status: Box::new(Reply::Teams { teams: vec![] }),
        restart: Box::new(Reply::Teams { teams: vec![] }),
    };
    let (code, stdout) = status_with(fake).await?;
    assert_eq!(code, Some(1));
    assert!(stdout.starts_with("daemon does not answer"), "stdout was {stdout:?}");
    assert!(
        stdout.contains("the daemon answered with teams"),
        "stdout was {stdout:?}"
    );
    Ok(())
}

/// A status request as a client of the service sends it.
const STATUS: &str = r#"{"verb":"status","from":"tester"}"#;

/// True once the service accepts a connection on `socket` and the socket's mode is 0600. The service creates the socket
/// file in `bind` and sets its mode afterwards, so a connection alone can precede the mode.
async fn serves_privately(socket: &Path) -> bool {
    UnixStream::connect(socket).await.is_ok()
        && std::fs::metadata(socket).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
}

/// Starts `agent hostctl serve` with a configuration in `root` that names `agents_home`, and waits until its socket
/// accepts connections. The socket is in `root/service`, which the service makes itself. The child is killed when the
/// returned handle is dropped.
async fn start_service(root: &Path, agents_home: &Path) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, agents_home))?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// Sends one request line to the service's socket and reads its one reply line.
async fn ask(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader, mut writer) = stream.into_split();
    writer.write_all(format!("{line}\n").as_bytes()).await?;
    let mut reply = String::new();
    tokio::time::timeout(IO_TIMEOUT, BufReader::new(reader).read_line(&mut reply)).await??;
    Ok(serde_json::from_str(&reply)?)
}

/// Serves the control protocol like [`serve`] with no blockers, but holds the answer to the first status request until
/// `release` is notified; `received` is notified when that request came in. The later status requests are answered at once:
/// the client negotiates the protocol with several of them.
async fn hold_status(listener: UnixListener, received: Arc<Notify>, release: Arc<Notify>) -> Result<(), TestError> {
    let mut held = false;
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            let (request, format) = Request::from_line_negotiated(&line)
                .map_err(|error| format!("the fake daemon cannot read a request: {error}"))?;
            if !held && matches!(request.command, Command::Status(_)) {
                held = true;
                received.notify_one();
                release.notified().await;
            }
            let response = answer(&request, &[])?;
            let text = Frame::Response(response).to_line_for(format)?;
            writer.write_all(text.as_bytes()).await?;
        }
    }
}

#[tokio::test]
async fn serve_answers_a_status_request_with_the_daemon_report() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let fake = tokio::spawn(serve(UnixListener::bind(home.join("agent.sock"))?, vec![]));
    let started = start_service(&root, &home).await;
    let reply = match &started {
        Ok((_, socket)) => ask(socket, STATUS).await,
        Err(error) => Err(error.to_string().into()),
    };
    stop(fake).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done);
    assert!(reply.text.contains("agent 1.2.3"), "{}", reply.text);
    assert!(reply.text.contains("nothing would be cut"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn serve_reports_a_daemon_that_does_not_answer() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let reply = ask(&socket, STATUS).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("does not answer"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn serve_runs_a_notify_request() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    Ok(())
}

/// A restart request is served: the service restarts the daemon unit with the fake `systemctl` of its `PATH`, and the
/// test daemon starts when it is called.
#[tokio::test]
async fn serve_runs_a_restart_request() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = start_daemon_when_restarted(log.clone(), home.join("agent.sock"), Arc::clone(&state));
    let (_service, socket) = start_service_for_restart(&root, &home, &bin, &root.join("notify.sh"), false, 4).await?;
    let reply = ask_for_restart(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

/// A line whose verb is not one of the service's verbs is refused, and the refusal names the verb.
#[tokio::test]
async fn serve_fails_a_request_with_an_unknown_verb() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let reply = ask(&socket, r#"{"verb":"reboot"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("reboot"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn serve_fails_a_line_that_is_not_a_request() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let reply = ask(&socket, "restart now").await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("cannot read the request"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn serve_keeps_its_socket_directory_private() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let directory_mode = std::fs::metadata(root.join("service"))?.permissions().mode() & 0o777;
    let socket_mode = std::fs::metadata(&socket)?.permissions().mode() & 0o777;
    assert_eq!(directory_mode, 0o700);
    assert_eq!(socket_mode, 0o600);
    Ok(())
}

#[tokio::test]
async fn a_second_request_while_one_runs_is_refused_with_75() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fake = tokio::spawn(hold_status(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&received),
        Arc::clone(&release),
    ));
    let (_service, socket) = start_service(&root, &home).await?;
    let first_socket = socket.clone();
    let first = tokio::spawn(async move { ask(&first_socket, STATUS).await });
    let held = tokio::time::timeout(IO_TIMEOUT, received.notified()).await;
    let second = ask(&socket, STATUS).await;
    release.notify_one();
    let first = first.await;
    stop(fake).await?;
    held?;
    let second = second?;
    let first = first??;
    assert_eq!(second.outcome, HostOutcome::Refused);
    assert!(second.text.contains("status"), "{}", second.text);
    assert_eq!(first.outcome, HostOutcome::Done);
    Ok(())
}

#[tokio::test]
async fn hostctl_log_records_each_request() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let fake = tokio::spawn(serve(UnixListener::bind(home.join("agent.sock"))?, vec![]));
    let started = start_service(&root, &home).await;
    let replies = match &started {
        Ok((_, socket)) => match ask(socket, STATUS).await {
            Ok(_) => ask(socket, r#"{"verb":"notify","title":"t","text":"x"}"#)
                .await
                .map(|_| ()),
            Err(error) => Err(error),
        },
        Err(error) => Err(error.to_string().into()),
    };
    stop(fake).await?;
    replies?;
    let log = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(
        lines[0].contains("verb=status") && lines[0].contains("from=\"tester\""),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains("outcome=done"), "{}", lines[0]);
    assert!(
        lines[1].contains("verb=notify") && lines[1].contains("outcome=done"),
        "{}",
        lines[1]
    );
    Ok(())
}

/// Starts `agent hostctl serve` like [`start_service`], with its stderr piped to the caller.
async fn start_service_piped(root: &Path, agents_home: &Path) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, agents_home))?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

#[tokio::test]
async fn serve_writes_each_request_to_its_stderr() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let fake = tokio::spawn(serve(UnixListener::bind(home.join("agent.sock"))?, vec![]));
    let mut started = start_service_piped(&root, &home).await;
    let outcome = match &mut started {
        Ok((child, socket)) => {
            let stderr = child.stderr.take();
            let read = async {
                let mut lines = BufReader::new(stderr.ok_or("the service has no stderr pipe")?).lines();
                loop {
                    let line = lines.next_line().await?.ok_or("the service closed its stderr")?;
                    if line.contains("hostctl request") {
                        return Ok::<String, TestError>(line);
                    }
                }
            };
            let asked = ask(socket, STATUS).await;
            let line = tokio::time::timeout(IO_TIMEOUT, read).await;
            asked.and_then(|_| line?)
        }
        Err(error) => Err(error.to_string().into()),
    };
    stop(fake).await?;
    let line = outcome?;
    assert!(line.contains("verb=\"status\""), "{line}");
    assert!(line.contains("outcome=\"done\""), "{line}");
    Ok(())
}

/// How long a test waits for the service's own limits, which are 10 seconds, to end a request or an answer.
const SERVICE_LIMIT: Duration = Duration::from_secs(15);

/// Runs `agent hostctl serve` with the configuration `text` in `root`, until it ends by itself, and returns its output.
async fn run_service_to_end(root: &Path, text: &str) -> Result<std::process::Output, TestError> {
    let config = root.join("hostctl-once.toml");
    std::fs::write(&config, text)?;
    let output = tokio::time::timeout(
        IO_TIMEOUT,
        ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
            .arg("hostctl")
            .arg("serve")
            .arg("--config")
            .arg(&config)
            .current_dir(root)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    Ok(output)
}

/// Runs `agent hostctl serve` with the configuration `text` in `root` and `envs` set, until it ends by itself, and
/// returns its output.
async fn run_service_with_envs(
    root: &Path,
    text: &str,
    envs: &[(&'static str, String)],
) -> Result<std::process::Output, TestError> {
    let config = root.join("hostctl-once.toml");
    std::fs::write(&config, text)?;
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .kill_on_drop(true);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = tokio::time::timeout(IO_TIMEOUT, command.output()).await??;
    Ok(output)
}

/// A set `AGENT_HOSTCTL_SAMPLE_SECONDS` that is not a whole number of seconds stops the service with a named error,
/// not a silent fallback to the live default.
#[tokio::test]
async fn an_unparsable_sample_seconds_stops_the_service_with_a_named_error() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let service = root.join("service");
    std::fs::create_dir(&service)?;
    let output = run_service_with_envs(
        &root,
        &configuration(&service, &home),
        &[("AGENT_HOSTCTL_SAMPLE_SECONDS", "not-a-count".to_owned())],
    )
    .await?;
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("AGENT_HOSTCTL_SAMPLE_SECONDS") && stderr.contains("not-a-count"),
        "{stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn a_stale_socket_left_by_a_stopped_service_is_replaced() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let service = root.join("service");
    std::fs::create_dir(&service)?;
    // Bind without listening: concurrent subprocesses may inherit the descriptor until exec, but none can keep this
    // stale fixture accepting connections after its owner drops it.
    tokio::net::UnixSocket::new_stream()?.bind(service.join("hostctl.sock"))?;
    let fake = tokio::spawn(serve(UnixListener::bind(home.join("agent.sock"))?, vec![]));
    let started = start_service(&root, &home).await;
    let reply = match &started {
        Ok((_, socket)) => ask(socket, STATUS).await,
        Err(error) => Err(error.to_string().into()),
    };
    stop(fake).await?;
    assert_eq!(reply?.outcome, HostOutcome::Done);
    Ok(())
}

#[tokio::test]
async fn a_second_service_is_refused_while_the_first_serves_the_socket() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_first, socket) = start_service(&root, &home).await?;
    let second = run_service_to_end(&root, &configuration(&root.join("service"), &home)).await?;
    assert_eq!(second.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("another hostctl service serves"), "{stderr}");
    // The first service still answers: the second one did not take its socket.
    let reply = ask(&socket, STATUS).await?;
    assert!(reply.text.contains("does not answer"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn a_file_that_is_not_a_socket_is_left_alone() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let service = root.join("service");
    std::fs::create_dir(&service)?;
    let path = service.join("hostctl.sock");
    std::fs::write(&path, "keep")?;
    let output = run_service_to_end(&root, &configuration(&service, &home)).await?;
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("exists and is not a socket"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&path)?, "keep");
    Ok(())
}

#[tokio::test]
async fn a_socket_path_without_a_directory_is_refused() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let text = configuration(&root.join("service"), &home).replace(
        &root.join("service").join("hostctl.sock").to_string_lossy().into_owned(),
        "hostctl.sock",
    );
    let output = run_service_to_end(&root, &text).await?;
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("needs a directory of its own"), "{stderr}");
    Ok(())
}

#[tokio::test]
async fn the_service_closes_a_connection_beyond_sixteen_at_once() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    // These sixteen send nothing, so the service holds them until its request timeout.
    let mut held = Vec::new();
    for _ in 0..16 {
        held.push(UnixStream::connect(&socket).await?);
    }
    let mut extra = UnixStream::connect(&socket).await?;
    let mut rest = String::new();
    let read = tokio::time::timeout(
        IO_TIMEOUT,
        tokio::io::AsyncReadExt::read_to_string(&mut extra, &mut rest),
    )
    .await??;
    drop(held);
    assert_eq!(read, 0, "{rest}");
    Ok(())
}

#[tokio::test]
async fn a_silent_client_gets_a_failed_reply_after_the_request_timeout() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let (reader, _writer) = UnixStream::connect(&socket).await?.into_split();
    let mut line = String::new();
    tokio::time::timeout(SERVICE_LIMIT, BufReader::new(reader).read_line(&mut line)).await??;
    let reply: HostReply = serde_json::from_str(&line)?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("cannot read the request"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn a_request_longer_than_64_kib_is_refused() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let reply = ask(&socket, &"a".repeat(70 * 1024)).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("cannot read the request"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn a_valid_request_padded_past_64_kib_is_refused_not_served() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    // The request object is complete within the bound; only the padding after it is longer than the bound.
    let padded = format!("{STATUS}{}", " ".repeat(70 * 1024));
    let reply = ask(&socket, &padded).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("cannot read the request"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn a_daemon_that_holds_its_answer_gives_a_failed_reply_after_the_daemon_timeout() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let fake = tokio::spawn(hold_status(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    ));
    let (_service, socket) = start_service(&root, &home).await?;
    let (reader, mut writer) = UnixStream::connect(&socket).await?.into_split();
    writer.write_all(format!("{STATUS}\n").as_bytes()).await?;
    let mut line = String::new();
    let answered = tokio::time::timeout(SERVICE_LIMIT, BufReader::new(reader).read_line(&mut line)).await;
    // The fake daemon holds the answer for good: it is cancelled, not released.
    stop(fake).await?;
    answered??;
    let reply: HostReply = serde_json::from_str(&line)?;
    assert_eq!(reply.outcome, HostOutcome::Done);
    assert!(reply.text.contains("daemon is alive but busy at"), "{}", reply.text);
    Ok(())
}

/// Starts `agent hostctl serve` like [`start_service`], with `notify` as its notify command instead of `true`. The
/// notify command is given the path of the notification file; a script of the fixture copies that file to `received`.
async fn start_service_with_notify(
    root: &Path,
    agents_home: &Path,
    notify: &Path,
) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    let text = configuration(&service, agents_home).replace(
        "notify = [\"true\"]",
        &format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
    );
    std::fs::write(&config, text)?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// Writes a notify command of the fixture: a shell script that copies the file it is given to `received`.
fn notify_script(root: &Path, received: &Path) -> Result<PathBuf, TestError> {
    let script = root.join("notify.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ncp \"$1\" '{}'\n", received.to_string_lossy()),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

#[tokio::test]
async fn notify_passes_a_file_to_the_notify_command() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = root.join("received.txt");
    let script = notify_script(&root, &received)?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let reply = ask(
        &socket,
        r#"{"verb":"notify","title":"Merge done","text":"line one\nline two"}"#,
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    // The file holds the title on its first line, then the text as it was sent.
    assert_eq!(std::fs::read_to_string(&received)?, "Merge done\nline one\nline two");
    Ok(())
}

#[tokio::test]
async fn notify_refuses_an_oversized_text() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = root.join("received.txt");
    let script = notify_script(&root, &received)?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let text = "x".repeat(8 * 1024 + 1);
    let line = format!(r#"{{"verb":"notify","title":"t","text":"{text}"}}"#);
    let reply = ask(&socket, &line).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("8192"), "{}", reply.text);
    assert!(!received.exists(), "the notify command ran for a refused text");
    Ok(())
}

#[tokio::test]
async fn notify_is_rate_limited() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let line = r#"{"verb":"notify","title":"t","text":"x"}"#;
    for sent in 1..=30 {
        let reply = ask(&socket, line).await?;
        assert_eq!(reply.outcome, HostOutcome::Done, "notification {sent}: {}", reply.text);
    }
    let reply = ask(&socket, line).await?;
    assert_eq!(reply.outcome, HostOutcome::Refused);
    assert!(reply.text.contains("30"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn notify_refuses_an_oversized_title() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = root.join("received.txt");
    let script = notify_script(&root, &received)?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let title = "t".repeat(121);
    let line = format!(r#"{{"verb":"notify","title":"{title}","text":"x"}}"#);
    let reply = ask(&socket, &line).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("120"), "{}", reply.text);
    assert!(!received.exists(), "the notify command ran for a refused title");
    Ok(())
}

#[tokio::test]
async fn notify_reports_a_notify_command_that_fails() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let script = root.join("notify.sh");
    std::fs::write(&script, "#!/bin/sh\nexit 3\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("exit status: 3"), "{}", reply.text);
    Ok(())
}

/// A request the service refuses to read (a restart, which is not a request of the service yet) is written to the log
/// with its outcome `failed`: a failed request is logged like a served one.
#[tokio::test]
async fn hostctl_log_records_a_failed_request() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let reply = ask(&socket, r#"{"verb":"reboot"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    let log = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("verb=invalid") && lines[0].contains("outcome=failed"),
        "{}",
        lines[0]
    );
    Ok(())
}

/// A notify whose command fails is logged twice: first the line that is written before the command runs, which says
/// `done` because the request is admitted, then the line of its failure, so the log tells what became of it.
#[tokio::test]
async fn hostctl_log_records_a_notify_whose_command_fails_twice() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let script = root.join("notify.sh");
    std::fs::write(&script, "#!/bin/sh\nexit 3\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    let log = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(
        lines[0].contains("verb=notify") && lines[0].contains("outcome=done"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("verb=notify") && lines[1].contains("outcome=failed"),
        "{}",
        lines[1]
    );
    Ok(())
}

/// The line of a notify is in the log before its command runs: the command copies the log as it runs, and the copy
/// holds the `done` line. A service that ran the command first would give a copy without it.
#[tokio::test]
async fn the_notify_line_is_logged_before_the_command_runs() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let log = root.join("service").join("hostctl.log");
    let seen = root.join("seen.txt");
    let script = root.join("notify.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncp '{}' '{}'\n",
            log.to_string_lossy(),
            seen.to_string_lossy()
        ),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let copy = std::fs::read_to_string(&seen)?;
    assert!(
        copy.contains("verb=notify") && copy.contains("outcome=done"),
        "the log as the command saw it: {copy}"
    );
    Ok(())
}

/// A notify whose log line cannot be written fails, and its command never runs: the log is written first, so a
/// notification the log does not record is not sent. The log path is made a directory after the service starts, so
/// that the service cannot open it for appending.
#[tokio::test]
async fn a_notify_whose_log_line_cannot_be_written_does_not_run_the_command() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let ran = root.join("ran.txt");
    let script = root.join("notify.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", ran.to_string_lossy()))?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let log = root.join("service").join("hostctl.log");
    std::fs::create_dir(&log)?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(
        !ran.exists(),
        "the notify command ran although its log line was not written"
    );
    Ok(())
}

/// Runs `agent hostctl notify` with the configuration at `config` and the given title and text, and returns its exit
/// code and its standard output.
async fn run_notify_client(config: &Path, title: &str, text: &str) -> Result<(Option<i32>, String), TestError> {
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("notify")
        .arg("--config")
        .arg(config)
        .arg("--title")
        .arg(title)
        .arg("--text")
        .arg(text)
        .kill_on_drop(true)
        .output()
        .await?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

#[tokio::test]
async fn notify_client_sends_the_notification_and_exits_0() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = root.join("received.txt");
    let script = notify_script(&root, &received)?;
    let (_service, _socket) = start_service_with_notify(&root, &home, &script).await?;
    let (code, out) = run_notify_client(&root.join("hostctl.toml"), "Merge done", "line one").await?;
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(std::fs::read_to_string(&received)?, "Merge done\nline one");
    Ok(())
}

#[tokio::test]
async fn notify_client_exits_75_when_the_hourly_limit_refuses() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    for _ in 0..30 {
        ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    }
    let (code, out) = run_notify_client(&root.join("hostctl.toml"), "t", "x").await?;
    assert_eq!(code, Some(75), "{out}");
    Ok(())
}

#[tokio::test]
async fn notify_client_exits_1_when_the_text_is_oversized() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, _socket) = start_service(&root, &home).await?;
    let text = "x".repeat(8 * 1024 + 1);
    let (code, out) = run_notify_client(&root.join("hostctl.toml"), "t", &text).await?;
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("8192"), "{out}");
    Ok(())
}

#[tokio::test]
async fn notify_client_exits_1_when_no_service_answers() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&root.join("service"), &root.join("home")))?;
    let (code, out) = run_notify_client(&config, "t", "x").await?;
    assert_eq!(code, Some(1), "{out}");
    Ok(())
}

/// The names of the notification files left in `service`, the directory of the service's socket.
fn leftover_notifications(service: &Path) -> Result<Vec<String>, TestError> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(service)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.starts_with("notification-") {
            names.push(name);
        }
    }
    Ok(names)
}

#[tokio::test]
async fn notify_leaves_no_notification_file_behind() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = root.join("received.txt");
    let script = notify_script(&root, &received)?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(received.exists(), "the notify command did not run");
    assert_eq!(leftover_notifications(&root.join("service"))?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn notify_leaves_no_notification_file_when_the_command_fails() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let script = root.join("notify.sh");
    std::fs::write(&script, "#!/bin/sh\nexit 3\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert_eq!(leftover_notifications(&root.join("service"))?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn notify_reports_a_notify_command_that_cannot_start() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let missing = root.join("missing-notify.sh");
    let (_service, socket) = start_service_with_notify(&root, &home, &missing).await?;
    let reply = ask(&socket, r#"{"verb":"notify","title":"t","text":"x"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);
    assert!(reply.text.contains("cannot start the notify command"), "{}", reply.text);
    assert_eq!(leftover_notifications(&root.join("service"))?, Vec::<String>::new());
    Ok(())
}

/// Runs `agent hostctl notify` with the configuration at `config`, and with `socket` instead of the socket it names when
/// `socket` is given; returns its exit code and its standard output.
async fn run_notify_client_on(
    config: &Path,
    socket: Option<&Path>,
    title: &str,
    text: &str,
) -> Result<(Option<i32>, String), TestError> {
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command.arg("hostctl").arg("notify").arg("--config").arg(config);
    if let Some(socket) = socket {
        command.arg("--socket").arg(socket);
    }
    let output = command
        .arg("--title")
        .arg(title)
        .arg("--text")
        .arg(text)
        .kill_on_drop(true)
        .output()
        .await?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

#[tokio::test]
async fn notify_client_reaches_the_service_at_the_socket_it_is_given() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let received = root.join("received.txt");
    let script = notify_script(&root, &received)?;
    let (_service, socket) = start_service_with_notify(&root, &home, &script).await?;
    // The configuration names a socket that nothing serves: only `--socket` reaches the service.
    let config = root.join("elsewhere.toml");
    std::fs::write(&config, configuration(&root.join("nowhere"), &home))?;
    let (code, out) = run_notify_client_on(&config, Some(&socket), "Merge done", "line one").await?;
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(std::fs::read_to_string(&received)?, "Merge done\nline one");
    Ok(())
}

/// Serves one connection of a client: reads its request line, writes `answer` and closes the connection.
async fn answer_once(listener: UnixListener, answer: &'static str) -> Result<(), TestError> {
    let (stream, _) = listener.accept().await?;
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    BufReader::new(reader).read_line(&mut line).await?;
    writer.write_all(answer.as_bytes()).await?;
    Ok(())
}

#[tokio::test]
async fn notify_client_exits_1_when_the_service_closes_without_answer() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let silent = root.join("silent");
    std::fs::create_dir(&silent)?;
    let fake = tokio::spawn(answer_once(UnixListener::bind(silent.join("hostctl.sock"))?, ""));
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&silent, &home))?;
    let (code, out) = run_notify_client(&config, "t", "x").await?;
    stop(fake).await?;
    assert_eq!(code, Some(1), "{out}");
    Ok(())
}

#[tokio::test]
async fn notify_client_exits_1_when_the_answer_is_not_a_reply() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let garbled = root.join("garbled");
    std::fs::create_dir(&garbled)?;
    let fake = tokio::spawn(answer_once(
        UnixListener::bind(garbled.join("hostctl.sock"))?,
        "this is not a reply\n",
    ));
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&garbled, &home))?;
    let (code, out) = run_notify_client(&config, "t", "x").await?;
    stop(fake).await?;
    assert_eq!(code, Some(1), "{out}");
    Ok(())
}

/// The restart request of the tests, asked in the default mode, which waits for the blockers to clear.
const RESTART: &str = r#"{"verb":"restart","from":"tester"}"#;

/// How long a restart may take in a test: a restart waits for the blockers in steps of ten seconds.
const RESTART_TIMEOUT: Duration = Duration::from_secs(60);

/// Writes a fake `systemctl` into `bin`: it appends its arguments to `log`, one call a line, and exits 0, so that no
/// unit of the machine is touched.
fn fake_systemctl(bin: &Path, log: &Path) -> Result<(), TestError> {
    std::fs::create_dir_all(bin)?;
    let script = bin.join("systemctl");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.to_string_lossy()),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// The calls the fake `systemctl` recorded in `log`, one line a call; none when it was never called.
fn systemctl_calls(log: &Path) -> Result<Vec<String>, TestError> {
    match std::fs::read_to_string(log) {
        Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(source.into()),
    }
}

/// Starts `agent hostctl serve` for the restart tests. Its `PATH` is the fake `systemctl` directory `bin` followed by the
/// system directories, never the inherited `PATH`, so the real `systemctl` is not reached. `allow_force` and
/// `restarts_per_hour` are written as given, and `notify` is its notify command. Waits until the socket accepts
/// connections; the child is killed when the returned handle is dropped.
async fn start_service_for_restart(
    root: &Path,
    agents_home: &Path,
    bin: &Path,
    notify: &Path,
    allow_force: bool,
    restarts_per_hour: u32,
) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    let text = configuration(&service, agents_home)
        .replace(
            "notify = [\"true\"]",
            &format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
        )
        .replace("allow_force = false", &format!("allow_force = {allow_force}"))
        .replace(
            "restarts_per_hour = 4",
            &format!("restarts_per_hour = {restarts_per_hour}"),
        );
    std::fs::write(&config, text)?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .current_dir(root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// What the fake daemon of a restart test answers: the blockers it reports, and how many restart checks it answered.
#[derive(Default)]
struct FakeDaemon {
    /// The blockers that a restart check reports; a test changes them while the daemon runs.
    blockers: Mutex<Vec<RestartBlocker>>,
    /// The restart checks answered so far.
    checks: AtomicUsize,
    /// Whether a restart check is held for [`HELD_FOR`]: the daemon is alive but does not answer in time.
    hold_check: AtomicBool,
    /// How many seconds after the first status request every status request is held before it is answered; zero
    /// answers at once.
    hold_status_secs: AtomicU64,
    /// The instant of the first status request, which the held answers are measured from; `None` until one came.
    first_status: Mutex<Option<tokio::time::Instant>>,
    /// Whether a restart check closes the connection without an answer.
    close_checks: AtomicBool,
    /// The restart checks answered before the first status request, which comes after a restart; `None` until then.
    checks_before_status: Mutex<Option<usize>>,
    /// Whether a restart check is answered with a reply of another command, which the service cannot read as blockers.
    wrong_check_reply: AtomicBool,
}

impl FakeDaemon {
    /// The restart checks answered before the first status request, if a status request came.
    fn checks_before_status(&self) -> Option<usize> {
        *self.checks_before_status.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How long a held answer is held: longer than any bound of the service.
const HELD_FOR: Duration = Duration::from_secs(3600);

/// Serves the control protocol on `listener` for a restart test: the status requests get the versions, the restart checks
/// get the blockers that `state` holds at that moment and count one check each, until the task is aborted.
async fn serve_daemon(listener: UnixListener, state: Arc<FakeDaemon>) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) if client_is_gone(&error) => break,
                Err(error) => return Err(error.into()),
            };
            let (request, format) = Request::from_line_negotiated(&line)
                .map_err(|error| format!("the fake daemon cannot read a request: {error}"))?;
            match request.command {
                Command::Status(_) => {
                    {
                        let mut before = state
                            .checks_before_status
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if before.is_none() {
                            *before = Some(state.checks.load(Ordering::SeqCst));
                        }
                    }
                    let held = state.hold_status_secs.load(Ordering::SeqCst);
                    if held > 0 {
                        let since = {
                            let mut first = state.first_status.lock().unwrap_or_else(PoisonError::into_inner);
                            *first.get_or_insert_with(tokio::time::Instant::now)
                        };
                        tokio::time::sleep_until(since + Duration::from_secs(held)).await;
                    }
                }
                Command::RestartCheck => {
                    if state.close_checks.load(Ordering::SeqCst) {
                        break;
                    }
                    if state.hold_check.load(Ordering::SeqCst) {
                        tokio::time::sleep(HELD_FOR).await;
                    }
                    state.checks.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
            let blockers = state.blockers.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let response =
                if matches!(request.command, Command::RestartCheck) && state.wrong_check_reply.load(Ordering::SeqCst) {
                    Response::ok(request.id, Reply::Teams { teams: vec![] })
                } else {
                    answer(&request, &blockers)?
                };
            let text = Frame::Response(response).to_line_for(format)?;
            match writer.write_all(text.as_bytes()).await {
                Ok(()) => {}
                Err(error) if client_is_gone(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Sends one request line to the service and waits up to [`RESTART_TIMEOUT`] for its reply line: a restart takes longer
/// than [`ask`] allows.
async fn ask_for_restart(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader, mut writer) = stream.into_split();
    writer.write_all(format!("{line}\n").as_bytes()).await?;
    let mut reply = String::new();
    tokio::time::timeout(RESTART_TIMEOUT, BufReader::new(reader).read_line(&mut reply)).await??;
    Ok(serde_json::from_str(&reply)?)
}

/// Starts the daemon of a restart test once the fake `systemctl` has been called: the daemon is dead until the restart
/// starts it, as it is on a host. Gives up after [`IO_TIMEOUT`] when the restart never calls `systemctl`.
fn start_daemon_when_restarted(
    log: PathBuf,
    socket: PathBuf,
    state: Arc<FakeDaemon>,
) -> JoinHandle<Result<(), TestError>> {
    tokio::spawn(async move {
        tokio::time::timeout(IO_TIMEOUT, async {
            while systemctl_calls(&log)?.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<(), TestError>(())
        })
        .await??;
        serve_daemon(UnixListener::bind(socket)?, state).await
    })
}

#[tokio::test]
async fn restart_waits_until_no_blocker() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_for_restart(&root, &home, &bin, &root.join("notify.sh"), false, 4).await?;
    let clear = {
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            // The blocker clears after the first check has seen it: the restart has to wait for a later check.
            let seen = tokio::time::timeout(IO_TIMEOUT, async {
                while state.checks.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            if seen.is_ok() {
                state.blockers.lock().unwrap_or_else(PoisonError::into_inner).clear();
            }
        })
    };
    let reply = ask_for_restart(&socket, RESTART).await;
    clear.await?;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        state.checks.load(Ordering::SeqCst) >= 2,
        "the restart checked again after the blocker"
    );
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn restart_revives_a_daemon_that_does_not_answer() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = start_daemon_when_restarted(log.clone(), home.join("agent.sock"), Arc::clone(&state));
    let (_service, socket) = start_service_for_restart(&root, &home, &bin, &root.join("notify.sh"), false, 4).await?;
    let reply = ask_for_restart(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        reply.text.contains("1.2.3"),
        "the reply names the version of the new daemon: {}",
        reply.text
    );
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn restart_force_is_refused_without_allow_force() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let (_service, socket) = start_service_for_restart(&root, &home, &bin, &root.join("notify.sh"), false, 4).await?;
    let reply = ask(&socket, r#"{"verb":"restart","mode":"force","from":"tester"}"#).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(reply.text.contains("allow_force"), "{}", reply.text);
    assert_eq!(systemctl_calls(&log)?, Vec::<String>::new(), "no unit is restarted");
    Ok(())
}

#[tokio::test]
async fn restarts_beyond_the_hourly_limit_are_refused() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_for_restart(&root, &home, &bin, &root.join("notify.sh"), false, 1).await?;
    let first = ask_for_restart(&socket, RESTART).await;
    let second = ask_for_restart(&socket, RESTART).await;
    stop(daemon).await?;
    let first = first?;
    let second = second?;
    assert_eq!(first.outcome, HostOutcome::Done, "{}", first.text);
    assert_eq!(second.outcome, HostOutcome::Refused, "{}", second.text);
    assert!(second.text.contains("restarts an hour"), "{}", second.text);
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()],
        "the refused restart restarts nothing"
    );
    Ok(())
}

#[tokio::test]
async fn restart_tells_the_human_how_it_ended() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("received.txt");
    let notify = notify_script(&root, &received)?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let (_service, socket) = start_service_for_restart(&root, &home, &bin, &notify, false, 4).await?;
    let reply = ask_for_restart(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let notice = std::fs::read_to_string(&received)?;
    assert!(notice.contains("restart"), "the notice names the request: {notice}");
    assert!(notice.contains("tester"), "the notice names who asked: {notice}");
    assert!(notice.contains("done"), "the notice names how it ended: {notice}");
    Ok(())
}

#[tokio::test]
async fn restart_client_exits_0_when_the_restart_is_done() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let (_service, _socket) = start_service_for_restart(&root, &home, &bin, &root.join("notify.sh"), false, 4).await?;
    let path = format!("{}:{}", bin.to_string_lossy(), std::env::var("PATH")?);
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("restart")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .env("PATH", path)
        .kill_on_drop(true)
        .output()
        .await?;
    stop(daemon).await?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1.2.3"), "the client prints the new version: {stdout}");
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

/// The text of a forced restart request.
const FORCE: &str = r#"{"verb":"restart","mode":"force","from":"tester"}"#;

/// How long a restart test waits for its answer: a restart may wait a minute for the daemon and another for `systemctl`.
const LONG_ANSWER: Duration = Duration::from_secs(150);

/// Writes a fake `systemctl` into `bin` that appends its arguments to `log` and then runs `body`, a shell fragment.
fn fake_systemctl_with(bin: &Path, log: &Path, body: &str) -> Result<(), TestError> {
    std::fs::create_dir_all(bin)?;
    let script = bin.join("systemctl");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n", log.to_string_lossy()),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Starts `agent hostctl serve` with the configuration of [`configuration`], where each `(from, to)` pair replaces the
/// text `from` by `to`. Its `PATH` is the fake `systemctl` directory `bin` and the system directories, never the
/// inherited `PATH`. Waits until the socket accepts connections; the child is killed when the handle is dropped.
async fn start_service_with(
    root: &Path,
    agents_home: &Path,
    bin: &Path,
    edits: &[(&str, String)],
) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    let mut text = configuration(&service, agents_home);
    for (from, to) in edits {
        text = text.replace(from, to);
    }
    std::fs::write(&config, text)?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .current_dir(root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// Sends one request line to the service and waits up to [`LONG_ANSWER`] for its reply line.
async fn ask_long(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader, mut writer) = stream.into_split();
    writer.write_all(format!("{line}\n").as_bytes()).await?;
    let mut reply = String::new();
    tokio::time::timeout(LONG_ANSWER, BufReader::new(reader).read_line(&mut reply)).await??;
    Ok(serde_json::from_str(&reply)?)
}

/// The lines of the service's `hostctl.log` in `root`, none when it has not been written.
fn hostctl_log(root: &Path) -> Result<Vec<String>, TestError> {
    match std::fs::read_to_string(root.join("service").join("hostctl.log")) {
        Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(source.into()),
    }
}

#[tokio::test]
async fn restart_forced_runs_at_once_when_allowed() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    // The daemon listens before the request, with a blocker: a forced restart that waited for it would be seen.
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let edits = [("allow_force = false", "allow_force = true".to_owned())];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let reply = ask_long(&socket, FORCE).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        state.checks_before_status(),
        Some(0),
        "a forced restart asks no blocker first"
    );
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn restart_restarts_each_unit_in_the_order_of_the_configuration() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = start_daemon_when_restarted(log.clone(), home.join("agent.sock"), Arc::clone(&state));
    let units = "units = [\"team-agents-web.service\", \"team-agents-daemon.service\"]";
    let edits = [("units = [\"team-agents-daemon.service\"]", units.to_owned())];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let reply = ask_long(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        systemctl_calls(&log)?,
        vec![
            "--user restart team-agents-web.service".to_owned(),
            "--user restart team-agents-daemon.service".to_owned(),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn restart_stops_at_a_unit_that_fails_and_logs_the_outcome() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl_with(
        &bin,
        &log,
        "case \"$3\" in team-agents-web.service) echo 'unit is masked' >&2; exit 1;; esac",
    )?;
    let units = "units = [\"team-agents-web.service\", \"team-agents-daemon.service\"]";
    let edits = [("units = [\"team-agents-daemon.service\"]", units.to_owned())];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let reply = ask_long(&socket, RESTART).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(reply.text.contains("team-agents-web.service"), "{}", reply.text);
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-web.service".to_owned()],
        "the unit after the failed one is not restarted"
    );
    let lines = hostctl_log(&root)?;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("outcome=done"), "{}", lines[0]);
    assert!(lines[1].contains("outcome=failed"), "{}", lines[1]);
    Ok(())
}

#[tokio::test]
async fn restart_refuses_when_the_blocker_stays() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let edits = [("wait_minutes = 240", "wait_minutes = 1".to_owned())];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let reply = ask_long(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    assert!(reply.text.contains("still blocked after 1 minutes"), "{}", reply.text);
    assert!(
        reply.text.contains(TASK),
        "the refusal names the blocker: {}",
        reply.text
    );
    assert!(
        systemctl_calls(&log)?.is_empty(),
        "no unit is restarted while a blocker stays"
    );
    Ok(())
}

#[tokio::test]
async fn restart_does_not_revive_a_daemon_that_is_slow_to_answer() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state.hold_check.store(true, Ordering::SeqCst);
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let asking = tokio::spawn(async move { ask_long(&socket, RESTART).await });
    // The first check gives up after ten seconds: a daemon that is slow is not a daemon that is dead.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let calls = systemctl_calls(&log);
    asking.abort();
    stop(daemon).await?;
    assert!(
        calls?.is_empty(),
        "a slow daemon is not restarted within its first poll"
    );
    Ok(())
}

#[tokio::test]
async fn restart_revives_a_daemon_that_closes_the_connection() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state.close_checks.store(true, Ordering::SeqCst);
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    // The daemon is alive but closes each restart check; once the restart has run, it answers again.
    let reopen = {
        let state = Arc::clone(&state);
        let log = log.clone();
        tokio::spawn(async move {
            tokio::time::timeout(IO_TIMEOUT, async {
                while systemctl_calls(&log)?.is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok::<(), TestError>(())
            })
            .await??;
            state.close_checks.store(false, Ordering::SeqCst);
            Ok::<(), TestError>(())
        })
    };
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let reply = ask_long(&socket, RESTART).await;
    stop(reopen).await?;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        systemctl_calls(&log)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn restart_fails_when_systemctl_never_ends() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl_with(&bin, &log, "exec sleep 600")?;
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let reply = ask_long(&socket, RESTART).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(reply.text.contains("team-agents-daemon.service"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn restart_fails_when_the_daemon_answers_after_the_bound() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state.hold_status_secs.store(62, Ordering::SeqCst);
    let daemon = start_daemon_when_restarted(log.clone(), home.join("agent.sock"), Arc::clone(&state));
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let reply = ask_long(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(reply.text.contains("does not answer"), "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn restart_waits_for_the_blocker_before_it_restarts() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let clear = {
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::timeout(IO_TIMEOUT, async {
                while state.checks.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            state.blockers.lock().unwrap_or_else(PoisonError::into_inner).clear();
            Ok::<(), TestError>(())
        })
    };
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let reply = ask_long(&socket, RESTART).await;
    stop(clear).await?;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        state.checks_before_status().is_some_and(|checks| checks >= 2),
        "the blocker was checked again before the unit was restarted: {:?}",
        state.checks_before_status()
    );
    Ok(())
}

#[tokio::test]
async fn restart_refusal_of_force_is_notified() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("received.txt");
    let notify = notify_script(&root, &received)?;
    let edits = [(
        "notify = [\"true\"]",
        format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
    )];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let reply = ask_long(&socket, FORCE).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    let notice = std::fs::read_to_string(&received)?;
    assert!(notice.contains("asked by: tester"), "{notice}");
    assert!(notice.contains("refused: force is not allowed"), "{notice}");
    assert_eq!(systemctl_calls(&log)?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn restart_refusal_by_the_hourly_limit_is_notified() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("received.txt");
    let notify = notify_script(&root, &received)?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let edits = [
        (
            "notify = [\"true\"]",
            format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
        ),
        ("restarts_per_hour = 4", "restarts_per_hour = 1".to_owned()),
    ];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let first = ask_long(&socket, RESTART).await;
    let second = ask_long(&socket, RESTART).await;
    stop(daemon).await?;
    assert_eq!(first?.outcome, HostOutcome::Done);
    let reply = second?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    let notice = std::fs::read_to_string(&received)?;
    assert!(notice.contains("result: refused: 1 restarts an hour"), "{notice}");
    assert!(notice.contains("asked by: tester"), "{notice}");
    Ok(())
}

#[tokio::test]
async fn restart_refused_while_another_runs_is_notified() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("received.txt");
    let notify = notify_script(&root, &received)?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let edits = [(
        "notify = [\"true\"]",
        format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
    )];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let first = {
        let socket = socket.clone();
        tokio::spawn(async move { ask_long(&socket, RESTART).await })
    };
    tokio::time::timeout(IO_TIMEOUT, async {
        while state.checks.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let reply = ask_long(&socket, RESTART).await;
    first.abort();
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    let notice = std::fs::read_to_string(&received)?;
    assert!(notice.contains("refused: a restart request is running"), "{notice}");
    assert!(notice.contains("asked by: tester"), "{notice}");
    Ok(())
}

#[tokio::test]
async fn restart_client_with_force_sends_the_force_mode() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let (_service, _socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("restart")
        .arg("--force")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .kill_on_drop(true)
        .output()
        .await?;
    stop(daemon).await?;
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("force is not allowed"), "{stdout}");
    assert_eq!(systemctl_calls(&log)?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn restart_client_sends_to_the_socket_it_is_given() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    // The configuration names a socket that nothing listens on: only the socket given on the command line is asked.
    std::fs::write(root.join("hostctl.toml"), configuration(&root.join("elsewhere"), &home))?;
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("restart")
        .arg("--force")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .arg("--socket")
        .arg(&socket)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .kill_on_drop(true)
        .output()
        .await?;
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("force is not allowed"), "{stdout}");
    assert_eq!(systemctl_calls(&log)?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn restart_fails_when_the_daemon_answers_the_check_with_another_reply() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let state = Arc::new(FakeDaemon::default());
    state.wrong_check_reply.store(true, Ordering::SeqCst);
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_with(&root, &home, &bin, &[]).await?;
    let reply = ask_long(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(reply.text.contains("another reply"), "{}", reply.text);
    assert_eq!(systemctl_calls(&log)?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn restart_client_names_the_request_it_cannot_send() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let service = root.join("service");
    std::fs::write(root.join("hostctl.toml"), configuration(&service, &root))?;
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("restart")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .kill_on_drop(true)
        .output()
        .await?;
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot send the request"), "{stderr}");
    assert!(!stderr.contains("notification"), "{stderr}");
    Ok(())
}

#[tokio::test]
async fn restart_fails_when_systemctl_cannot_start() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    // The service's PATH holds an empty directory only: no `systemctl` can be found, so none is run.
    let empty = root.join("empty");
    std::fs::create_dir(&empty)?;
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, &home))?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .env("PATH", empty.to_string_lossy().into_owned())
        .current_dir(&root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let reply = ask_long(&socket, RESTART).await;
    drop(child);
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(
        reply.text.contains("cannot start systemctl for the unit"),
        "{}",
        reply.text
    );
    assert!(reply.text.contains("team-agents-daemon.service"), "{}", reply.text);
    Ok(())
}

/// Writes a notify command of the fixture that appends each notification it is given to `received`, one after another.
fn notice_log_script(root: &Path, received: &Path) -> Result<PathBuf, TestError> {
    let script = root.join("notice-log.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncat \"$1\" >> '{0}'\necho >> '{0}'\n",
            received.to_string_lossy()
        ),
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

#[tokio::test]
async fn restart_refuses_a_requester_that_is_not_plain_text() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("notices.log");
    let notify = notice_log_script(&root, &received)?;
    let edits = [(
        "notify = [\"true\"]",
        format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
    )];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    // The `from` of a request is text the requester chose: an escape sequence, or more than 120 characters, is refused.
    let escape = r#"{"verb":"restart","mode":"force","from":"\u001b[2Jsupervisor"}"#;
    let too_long = format!(r#"{{"verb":"restart","mode":"force","from":"{}"}}"#, "x".repeat(121));
    for line in [escape.to_owned(), too_long] {
        let reply = ask(&socket, &line).await?;
        assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    }
    assert!(
        !received.exists(),
        "no notice is sent for a requester that is not plain text"
    );
    assert!(systemctl_calls(&log)?.is_empty(), "no unit is restarted");
    Ok(())
}

#[tokio::test]
async fn restart_notices_are_limited_per_hour() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("notices.log");
    let notify = notice_log_script(&root, &received)?;
    let edits = [(
        "notify = [\"true\"]",
        format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
    )];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    for sent in 1..=31 {
        let reply = ask(&socket, FORCE).await?;
        assert_eq!(reply.outcome, HostOutcome::Failed, "refusal {sent}: {}", reply.text);
    }
    let notices = std::fs::read_to_string(&received)?;
    assert_eq!(notices.matches("asked by: tester").count(), 30, "{notices}");
    assert!(systemctl_calls(&log)?.is_empty(), "no unit is restarted");
    Ok(())
}

#[tokio::test]
async fn restart_outcome_notices_are_not_used_up_by_refusals() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    let received = root.join("notices.log");
    let notify = notice_log_script(&root, &received)?;
    let edits = [(
        "notify = [\"true\"]",
        format!("notify = [{:?}]", notify.to_string_lossy().into_owned()),
    )];
    // No daemon listens until the restart has run: the restart revives it, and its outcome is what the human is told.
    let state = Arc::new(FakeDaemon::default());
    let daemon = start_daemon_when_restarted(log.clone(), home.join("agent.sock"), Arc::clone(&state));
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    for sent in 1..=30 {
        let reply = ask(&socket, FORCE).await?;
        assert_eq!(reply.outcome, HostOutcome::Failed, "refusal {sent}: {}", reply.text);
    }
    let reply = ask_long(&socket, RESTART).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let notices = std::fs::read_to_string(&received)?;
    assert_eq!(
        notices.matches("asked by: tester").count(),
        31,
        "the outcome of the restart is notified after 30 refusals: {notices}"
    );
    assert!(notices.contains("hostctl restart: done"), "{notices}");
    Ok(())
}

#[tokio::test]
async fn restart_does_not_revive_a_daemon_whose_backlog_is_full() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let log = bin.join("calls.log");
    fake_systemctl(&bin, &log)?;
    // The daemon's listener never accepts: its backlog fills, and a connect then fails with WouldBlock. The daemon is
    // alive but busy, so it is not dead and must not be restarted at once.
    let agent_sock = home.join("agent.sock");
    let listener = UnixListener::bind(&agent_sock)?;
    let mut held = Vec::new();
    loop {
        match UnixStream::connect(&agent_sock).await {
            Ok(stream) => held.push(stream),
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "{error}");
                break;
            }
        }
        assert!(held.len() < 10_000, "the listener's backlog never filled");
    }
    let edits = [("wait_minutes = 240", "wait_minutes = 1".to_owned())];
    let (_service, socket) = start_service_with(&root, &home, &bin, &edits).await?;
    let reply = ask_long(&socket, RESTART).await;
    drop(held);
    drop(listener);
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    assert!(
        systemctl_calls(&log)?.is_empty(),
        "no unit is restarted while the daemon is busy"
    );
    Ok(())
}

/// A requester that is not plain text is refused, and the refusal is logged with the requester escaped: the log keeps the
/// audit trail of every request, and no raw control character reaches the file.
#[tokio::test]
async fn restart_logs_a_refused_requester_that_is_too_long() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    // 121 characters: one more than the 120 a requester may have.
    let too_long = "s".repeat(121);
    let request = format!(r#"{{"verb":"restart","mode":"force","from":"{too_long}"}}"#);
    let reply = ask(&socket, &request).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    let log = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("verb=restart") && lines[0].contains("outcome=failed"),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains(&format!("from=\"{too_long}\"")), "{}", lines[0]);
    Ok(())
}

#[tokio::test]
async fn restart_logs_a_refused_requester_by_its_escaped_text() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let (_service, socket) = start_service(&root, &home).await?;
    let escape = r#"{"verb":"restart","mode":"force","from":"\u001b[2Jsupervisor"}"#;
    let reply = ask(&socket, escape).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    let log = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("verb=restart") && lines[0].contains("outcome=failed"),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains(r"\u{1b}[2Jsupervisor"), "{}", lines[0]);
    assert!(!log.contains('\u{1b}'), "{log:?}");
    Ok(())
}

/// The request that asks for a rebuild of the image.
const REBUILD: &str = r#"{"verb":"rebuild","from":"tester"}"#;

/// The image name that the rebuild tests give the configuration.
const IMAGE: &str = "localhost/team-agents";

/// How long a rebuild test waits for the service to start over when `origin/main` moves: the service polls it once a minute.
const MAIN_MOVES_WITHIN: Duration = Duration::from_secs(150);

/// Runs `git` in `dir` with a fixed identity and returns its standard output without the final newline; fails when git
/// fails, with its standard error.
fn git(dir: &Path, args: &[&str]) -> Result<String, TestError> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!("git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}

/// Writes an executable script at `path` that runs `body` with `/bin/sh`.
fn write_script(path: &Path, body: &str) -> Result<(), TestError> {
    std::fs::write(path, format!("#!/bin/sh\n{body}"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// The lines a fake command appended to `log`, none when it was never called.
fn lines_of(log: &Path) -> Result<Vec<String>, TestError> {
    match std::fs::read_to_string(log) {
        Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(source.into()),
    }
}

/// Creates `root/origin`, a repository with one commit on `main`, and clones it to `root/service/clone`, the clone that
/// `rebuild` updates. Returns the two paths.
fn origin_and_clone(root: &Path) -> Result<(PathBuf, PathBuf), TestError> {
    let origin = root.join("origin");
    std::fs::create_dir(&origin)?;
    git(&origin, &["init", "-q", "-b", "main"])?;
    advance_origin(&origin, "one\n")?;
    let clone = root.join("service").join("clone");
    std::fs::create_dir_all(root.join("service"))?;
    git(
        root,
        &["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()],
    )?;
    Ok((origin, clone))
}

/// Commits `text` to `README` on the branch of `origin` and returns the new commit.
fn advance_origin(origin: &Path, text: &str) -> Result<String, TestError> {
    std::fs::write(origin.join("README"), text)?;
    git(origin, &["add", "README"])?;
    git(origin, &["commit", "-q", "-m", "advance"])?;
    git(origin, &["rev-parse", "HEAD"])
}

/// Writes a fake `build` command into `bin`: it appends the image it is given in `IMAGE` to `log`, one build a line, and
/// the names in its directory to `log.files`, one listing a build.
fn fake_build(bin: &Path, log: &Path) -> Result<PathBuf, TestError> {
    std::fs::create_dir_all(bin)?;
    let script = bin.join("build");
    write_script(
        &script,
        &format!(
            "echo \"$IMAGE\" >> '{log}'\nls -A >> '{log}.files'\n",
            log = log.to_string_lossy()
        ),
    )?;
    fake_systemd_run(bin)?;
    Ok(script)
}

/// Writes a fake `systemd-run` into `bin`, which the build of a rebuild runs through: it runs the command after `--` in
/// the directory and with the variables the unit is given, and gives its status, as `systemd-run --wait --pipe` does.
fn fake_systemd_run(bin: &Path) -> Result<(), TestError> {
    write_script(
        &bin.join("systemd-run"),
        r#"unit=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --) shift; break ;;
    --unit=*) unit="${1#--unit=}" ;;
    --setenv=*) export "${1#--setenv=}" ;;
    --working-directory=*) cd "${1#--working-directory=}" || exit 1 ;;
    -p) shift ;;
  esac
  shift
done
export TEAM_AGENTS_FAKE_UNIT="$unit"
exec "$@"
"#,
    )
}

/// The bare mirror of the pinned origin that `rebuild` keeps in the state directory of the test, `root/state`.
fn mirror_of(root: &Path) -> PathBuf {
    root.join("state").join("team-agents-hostctl").join("origin.git")
}

/// Writes a fake `podman` into `bin` that appends its arguments to `log`. The image `main-<sha>` named `new_tag` is the
/// newest one; the older `main-*` images are `aaa`, `bbb` and `ccc` in that order. `rmi` fails while `bin/rmi-fails`
/// exists.
/// `image exists` for `latest` answers 1 while `bin/no-latest` exists.
fn fake_podman(bin: &Path, log: &Path, new_tag: &str) -> Result<(), TestError> {
    let template = r#"echo "$@" >> 'LOG'
case "$*" in
  "image exists "*latest)
    if [ -e 'BIN/no-latest' ]; then exit 1; fi
    exit 0 ;;
  "image exists "*) exit 0 ;;
  "images --format {{.Tag}} "*) printf 'latest\nprevious\nmain-aaa\nmain-bbb\nmain-ccc\nNEW\n'; exit 0 ;;
  "image inspect --format {{.Created.Unix}} "*)
    case "$*" in
      *main-aaa) echo 100 ;;
      *main-bbb) echo 200 ;;
      *main-ccc) echo 300 ;;
      *) echo 400 ;;
    esac
    exit 0 ;;
  "rmi "*)
    if [ -e 'BIN/rmi-fails' ]; then echo "rmi refused" >&2; exit 1; fi
    exit 0 ;;
  *) exit 0 ;;
esac
"#;
    let body = template
        .replace("LOG", &log.to_string_lossy())
        .replace("NEW", new_tag)
        .replace("BIN", &bin.to_string_lossy());
    write_script(&bin.join("podman"), &body)
}

/// Starts `agent hostctl serve` for the rebuild tests with `origin` as the pinned origin: `build` is the build command,
/// the state directory is `root/state`, and the `PATH` is `bin` followed by the system directories. Waits until the
/// socket accepts connections.
async fn start_service_for_rebuild(
    root: &Path,
    agents_home: &Path,
    bin: &Path,
    build: &Path,
) -> Result<(Child, PathBuf), TestError> {
    start_service_with_origin(root, agents_home, bin, build, Some(&root.join("origin"))).await
}

/// Starts `agent hostctl serve` like [`start_service_for_rebuild`], with `origin` as the `origin` key of the
/// configuration, or without the key when it is `None`.
async fn start_service_with_origin(
    root: &Path,
    agents_home: &Path,
    bin: &Path,
    build: &Path,
    origin: Option<&Path>,
) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    let mut text = configuration(&service, agents_home)
        .replace(
            "build = [\"true\"]",
            &format!("build = [{:?}]", build.to_string_lossy().into_owned()),
        )
        .replace(
            "notify = [\"true\"]",
            &format!("notify = [{:?}]", root.join("notify.sh").to_string_lossy().into_owned()),
        );
    if let Some(origin) = origin {
        text = format!("{text}origin = {:?}\n", origin.to_string_lossy().into_owned());
    }
    std::fs::write(&config, text)?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .env("XDG_STATE_HOME", root.join("state"))
        .current_dir(root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// Waits until `log` has at least `count` lines, for at most [`MAIN_MOVES_WITHIN`].
async fn wait_for_lines(log: &Path, count: usize) -> Result<(), TestError> {
    tokio::time::timeout(MAIN_MOVES_WITHIN, async {
        while lines_of(log)?.len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<(), TestError>(())
    })
    .await?
}

/// Sends one request line to the service and waits up to `within` for its reply line; for a rebuild that waits
/// through several polls of `origin/main`, which takes longer than [`LONG_ANSWER`].
async fn ask_within(socket: &Path, line: &str, within: Duration) -> Result<HostReply, TestError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader, mut writer) = stream.into_split();
    writer.write_all(format!("{line}\n").as_bytes()).await?;
    let mut reply = String::new();
    tokio::time::timeout(within, BufReader::new(reader).read_line(&mut reply)).await??;
    Ok(serde_json::from_str(&reply)?)
}

/// How long the reply to a rebuild that makes three passes may take: three polls of `origin/main` and the builds.
const THREE_PASSES_WITHIN: Duration = Duration::from_secs(400);

/// The short sha that the image of a build is tagged with.
fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

#[tokio::test]
async fn rebuild_fast_forwards_builds_tags_and_restarts() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, clone) = origin_and_clone(&root)?;
    let before = git(&clone, &["rev-parse", "HEAD"])?;
    let target = advance_origin(&origin, "two\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, &format!("main-{}", short(&target)))?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        git(&mirror_of(&root), &["rev-parse", "refs/hostctl/main"])?,
        target,
        "the mirror of the pinned origin holds its main"
    );
    assert_eq!(
        git(&clone, &["rev-parse", "HEAD"])?,
        before,
        "the clone is not used: it is not fetched, merged or built in"
    );
    assert_eq!(
        lines_of(&builds)?,
        vec![format!("{IMAGE}:main-{}", short(&target))],
        "the build names the image of the new commit"
    );
    assert!(
        !root.join("state").join("team-agents-hostctl").join("build").exists(),
        "the export of the build is removed"
    );
    let podman = lines_of(&podman_log)?;
    assert!(
        podman.contains(&format!("tag {IMAGE}:latest {IMAGE}:previous")),
        "the old latest becomes previous: {podman:?}"
    );
    assert!(
        podman.contains(&format!("tag {IMAGE}:main-{} {IMAGE}:latest", short(&target))),
        "the new image becomes latest: {podman:?}"
    );
    assert_eq!(
        systemctl_calls(&calls)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

/// The part of a fake `systemd-run` that runs the command after `--` as [`fake_systemd_run`] does: it names the unit,
/// sets its variables and directory, and runs the command.
const FAKE_SYSTEMD_RUN_RUNS: &str = r#"unit=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --) shift; break ;;
    --unit=*) unit="${1#--unit=}" ;;
    --setenv=*) export "${1#--setenv=}" ;;
    --working-directory=*) cd "${1#--working-directory=}" || exit 1 ;;
    -p) shift ;;
  esac
  shift
done
export TEAM_AGENTS_FAKE_UNIT="$unit"
exec "$@"
"#;

/// Writes a fake `systemd-run` into `bin` that appends each of its arguments to `log`, one per line, and then runs
/// the command after `--` as [`fake_systemd_run`] does.
fn recording_systemd_run(bin: &Path, log: &Path) -> Result<(), TestError> {
    let record = format!("printf '%s\\n' \"$@\" >> '{}'\n", log.to_string_lossy());
    write_script(&bin.join("systemd-run"), &(record + FAKE_SYSTEMD_RUN_RUNS))
}

#[tokio::test]
async fn rebuild_builds_in_a_unit_that_is_part_of_the_service() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, &format!("main-{}", short(&target)))?;
    let units = bin.join("systemd-run.log");
    recording_systemd_run(&bin, &units)?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        lines_of(&units)?.contains(&"PartOf=agent-hostctl.service".to_owned()),
        "the build unit is part of the hostctl service, so systemd stops it when the service stops or restarts"
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_refuses_attempts_beyond_the_hourly_limit_when_builds_fail() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = bin.join("build");
    write_script(&build, &format!("echo \"$IMAGE\" >> '{}'\nexit 1\n", builds.display()))?;
    fake_systemd_run(&bin)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, &format!("main-{}", short(&target)))?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    // The limit is restarts_per_hour = 4 in the test configuration: the fifth attempt of the hour is refused.
    let mut outcomes = Vec::new();
    for _ in 0..5 {
        match ask_long(&socket, REBUILD).await {
            Ok(reply) => outcomes.push(reply.outcome),
            Err(error) => {
                stop(daemon).await?;
                return Err(error);
            }
        }
    }
    stop(daemon).await?;
    assert_eq!(
        outcomes,
        vec![
            HostOutcome::Failed,
            HostOutcome::Failed,
            HostOutcome::Failed,
            HostOutcome::Failed,
            HostOutcome::Refused,
        ],
        "a failed build still uses one of the attempts of the hour"
    );
    assert_eq!(
        lines_of(&builds)?.len(),
        4,
        "the fifth attempt is refused before anything is fetched or built"
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_removes_the_export_when_the_build_fails() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let build = bin.join("build");
    write_script(&build, "exit 1\n")?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, &format!("main-{}", short(&target)))?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(
        !root.join("state").join("team-agents-hostctl").join("build").exists(),
        "the export of a build that failed is removed"
    );
    if podman_log.exists() {
        assert!(
            !lines_of(&podman_log)?.iter().any(|line| line.starts_with("tag")),
            "no image is tagged after a failed build"
        );
    }
    Ok(())
}

#[tokio::test]
async fn rebuild_ignores_a_dirty_clone() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    std::fs::write(clone.join("README"), "edited by hand\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, "main-000000000000")?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        std::fs::read_to_string(clone.join("README"))?,
        "edited by hand\n",
        "the clone is left as it is"
    );
    assert_eq!(lines_of(&builds)?, vec![format!("{IMAGE}:main-{}", short(&target))]);
    assert!(
        lines_of(&podman_log)?.contains(&format!("tag {IMAGE}:main-{} {IMAGE}:latest", short(&target))),
        "the new image becomes latest"
    );
    assert_eq!(
        systemctl_calls(&calls)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_ignores_a_diverged_clone() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, clone) = origin_and_clone(&root)?;
    // The clone commits what origin/main does not have, and origin/main moves on: the clone cannot be fast-forwarded.
    std::fs::write(clone.join("LOCAL"), "local\n")?;
    git(&clone, &["add", "LOCAL"])?;
    git(&clone, &["commit", "-q", "-m", "local"])?;
    let before = git(&clone, &["rev-parse", "HEAD"])?;
    let target = advance_origin(&origin, "two\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, "main-000000000000")?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        git(&clone, &["rev-parse", "HEAD"])?,
        before,
        "the clone is not reset or moved"
    );
    assert_eq!(lines_of(&builds)?, vec![format!("{IMAGE}:main-{}", short(&target))]);
    assert!(
        lines_of(&podman_log)?.contains(&format!("tag {IMAGE}:main-{} {IMAGE}:latest", short(&target))),
        "the new image becomes latest"
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_starts_over_when_main_moves() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    fake_podman(&bin, &bin.join("podman.log"), "main-000000000000")?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let asking = tokio::spawn(async move { ask_long(&socket, REBUILD).await });
    // The restart waits for the blocker, which stays, so the rebuild is still waiting when origin/main moves.
    wait_for_lines(&builds, 1).await?;
    let newer = advance_origin(&origin, "three\n")?;
    wait_for_lines(&builds, 2).await?;
    state.blockers.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let reply = asking.await?;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        git(&mirror_of(&root), &["rev-parse", "refs/hostctl/main"])?,
        newer,
        "the rebuild went on from the newer commit"
    );
    let images = lines_of(&builds)?;
    assert_eq!(
        images.last().map(String::as_str),
        Some(format!("{IMAGE}:main-{}", short(&newer)).as_str()),
        "the last build is the newer commit: {images:?}"
    );
    assert_eq!(
        systemctl_calls(&calls)?,
        vec!["--user restart team-agents-daemon.service".to_owned()],
        "the daemon is restarted once, after the blocker cleared"
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_refuses_a_third_move_of_main_while_it_waits() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    fake_podman(&bin, &bin.join("podman.log"), "main-000000000000")?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let asking = tokio::spawn(async move { ask_within(&socket, REBUILD, THREE_PASSES_WITHIN).await });
    // The blocker never clears, so each pass waits until origin/main moves again: three passes, then a refusal.
    for pass in 1..=3 {
        wait_for_lines(&builds, pass).await?;
        advance_origin(&origin, &format!("move {pass}\n"))?;
    }
    let reply = asking.await?;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    assert!(
        reply.text.contains("moved while the rebuild waited"),
        "the reply gives the reason: {}",
        reply.text
    );
    assert_eq!(lines_of(&builds)?.len(), 3, "three passes are built, no fourth");
    assert!(systemctl_calls(&calls)?.is_empty(), "the daemon is not restarted");
    Ok(())
}

#[tokio::test]
async fn rebuild_keeps_previous_on_the_image_the_daemon_ran_when_main_moves() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, "main-000000000000")?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let asking = tokio::spawn(async move { ask_long(&socket, REBUILD).await });
    // The first build is made and tagged `latest` before the restart waits; origin/main then moves, so a second pass runs.
    wait_for_lines(&builds, 1).await?;
    advance_origin(&origin, "three\n")?;
    wait_for_lines(&builds, 2).await?;
    state.blockers.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let reply = asking.await?;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let moves = lines_of(&podman_log)?
        .into_iter()
        .filter(|line| line == &format!("tag {IMAGE}:latest {IMAGE}:previous"))
        .count();
    assert_eq!(
        moves, 1,
        "`latest` moves to `previous` once: after a start-over `previous` still names the image the daemon ran"
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_tags_the_first_image_latest_when_there_is_no_latest_yet() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    // No image is `latest` yet: there is nothing to make `previous` of.
    std::fs::write(bin.join("no-latest"), "")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, &format!("main-{}", short(&target)))?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let podman = lines_of(&podman_log)?;
    assert!(
        podman
            .iter()
            .all(|line| !line.starts_with("tag ") || !line.ends_with(&format!(" {IMAGE}:previous"))),
        "no image becomes previous when there was no latest: {podman:?}"
    );
    assert!(
        podman.contains(&format!("tag {IMAGE}:main-{} {IMAGE}:latest", short(&target))),
        "the new image becomes latest: {podman:?}"
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_reports_a_failed_prune_and_succeeds() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    let podman_log = bin.join("podman.log");
    fake_podman(&bin, &podman_log, &format!("main-{}", short(&target)))?;
    std::fs::write(bin.join("rmi-fails"), "")?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        reply.text.contains(&format!("{IMAGE}:main-aaa")),
        "the reply names the image that was not removed: {}",
        reply.text
    );
    assert_eq!(
        lines_of(&podman_log)?
            .iter()
            .filter(|line| line.starts_with("rmi "))
            .cloned()
            .collect::<Vec<_>>(),
        vec![format!("rmi {IMAGE}:main-aaa"), format!("rmi {IMAGE}:main-bbb")],
        "the two oldest main-* images are the ones removed"
    );
    assert_eq!(
        systemctl_calls(&calls)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_client_exits_0_when_the_rebuild_is_done() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let build = fake_build(&bin, &bin.join("builds.log"))?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    fake_podman(&bin, &bin.join("podman.log"), &format!("main-{}", short(&target)))?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let (_service, _socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let path = format!("{}:{}", bin.to_string_lossy(), std::env::var("PATH")?);
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("rebuild")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .env("PATH", path)
        .kill_on_drop(true)
        .output()
        .await?;
    stop(daemon).await?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1.2.3"), "the client prints the new version: {stdout}");
    assert_eq!(
        systemctl_calls(&calls)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_client_exits_0_when_the_clone_is_dirty() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    fake_podman(&bin, &bin.join("podman.log"), "main-000000000000")?;
    let (_origin, clone) = origin_and_clone(&root)?;
    std::fs::write(clone.join("README"), "edited by hand\n")?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let (_service, _socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let path = format!("{}:{}", bin.to_string_lossy(), std::env::var("PATH")?);
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("rebuild")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .env("PATH", path)
        .kill_on_drop(true)
        .output()
        .await?;
    stop(daemon).await?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("built "),
        "the client prints the reply: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(lines_of(&builds)?.len(), 1, "the build runs on origin/main");
    Ok(())
}

#[tokio::test]
async fn rebuild_does_not_run_what_the_clone_plants() -> Result<(), TestError> {
    // The clone is writable by the container: its post-merge hook, its core.fsmonitor command, a GNUmakefile that git
    // does not show (excluded) and an entry marked skip-worktree are planted. rebuild reads origin, never the clone.
    let (reply, clone, builds, dir) = rebuild_of_a_prepared_clone(|clone| {
        write_script(
            &clone.join(".git").join("hooks").join("post-merge"),
            &format!("touch '{}'\n", clone.join("hook-ran").to_string_lossy()),
        )?;
        // The index is refreshed before the fsmonitor is planted: update-index would run the planted command itself.
        git(clone, &["update-index", "--skip-worktree", "README"])?;
        let fsmonitor = clone.join("fsmonitor.sh");
        write_script(
            &fsmonitor,
            &format!("touch '{}'\n", clone.join("fsmonitor-ran").to_string_lossy()),
        )?;
        git(clone, &["config", "core.fsmonitor", &fsmonitor.to_string_lossy()])?;
        std::fs::write(clone.join("GNUmakefile"), "all:\n\ttouch make-ran\n")?;
        std::fs::write(clone.join(".git").join("info").join("exclude"), "GNUmakefile\n")?;
        Ok(())
    })
    .await?;
    let root = dir.path().canonicalize()?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    for marker in ["hook-ran", "fsmonitor-ran", "make-ran"] {
        assert!(
            !clone.join(marker).exists(),
            "{marker} is not written: the clone is not run"
        );
    }
    let files = std::fs::read_to_string(format!("{}.files", builds.to_string_lossy()))?;
    assert!(
        !files.lines().any(|name| name == "GNUmakefile" || name == ".git"),
        "the build runs in an export of origin/main, not in the clone: {files}"
    );
    assert!(mirror_of(&root).is_dir(), "the mirror of the pinned origin is kept");
    Ok(())
}

/// Runs `rebuild` on a clone that `prepare` changed before the request. Gives the reply, the clone, the log of the
/// builds and the temporary directory, which must live as long as the paths are read.
async fn rebuild_of_a_prepared_clone(
    prepare: impl FnOnce(&Path) -> Result<(), TestError>,
) -> Result<(HostReply, PathBuf, PathBuf, tempfile::TempDir), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    fake_podman(&bin, &bin.join("podman.log"), &format!("main-{}", short(&target)))?;
    prepare(&clone)?;
    let state = Arc::new(FakeDaemon::default());
    let daemon = tokio::spawn(serve_daemon(UnixListener::bind(home.join("agent.sock"))?, state));
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    Ok((reply?, clone, builds, dir))
}

#[tokio::test]
async fn rebuild_refuses_when_hostctl_names_no_origin() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    origin_and_clone(&root)?;
    fake_podman(&bin, &bin.join("podman.log"), "main-000000000000")?;
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::new(FakeDaemon::default()),
    ));
    let (_service, socket) = start_service_with_origin(&root, &home, &bin, &build, None).await?;
    let reply = ask_long(&socket, REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    assert!(
        reply.text.contains("origin"),
        "the reply names the missing key: {}",
        reply.text
    );
    assert!(lines_of(&builds)?.is_empty(), "nothing is built");
    assert!(!mirror_of(&root).exists(), "nothing is fetched");
    Ok(())
}

/// A rebuild that restarts at once, without waiting for the blockers.
const FORCED_REBUILD: &str = r#"{"verb":"rebuild","mode":"force","from":"tester"}"#;

/// Starts `agent hostctl serve` for a rebuild as [`start_service_for_rebuild`] does, with `allow_force = true`.
async fn start_service_for_forced_rebuild(
    root: &Path,
    agents_home: &Path,
    bin: &Path,
    build: &Path,
) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    let text = configuration(&service, agents_home)
        .replace(
            "build = [\"true\"]",
            &format!("build = [{:?}]", build.to_string_lossy().into_owned()),
        )
        .replace(
            "notify = [\"true\"]",
            &format!("notify = [{:?}]", root.join("notify.sh").to_string_lossy().into_owned()),
        )
        .replace("allow_force = false", "allow_force = true");
    let text = format!(
        "{text}origin = {:?}\n",
        root.join("origin").to_string_lossy().into_owned()
    );
    std::fs::write(&config, text)?;
    let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .env("XDG_STATE_HOME", root.join("state"))
        .current_dir(root)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

#[tokio::test]
async fn rebuild_force_is_refused_without_allow_force() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    fake_podman(&bin, &bin.join("podman.log"), &format!("main-{}", short(&target)))?;
    let (_service, socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, FORCED_REBUILD).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(reply.text.contains("allow_force"), "{}", reply.text);
    assert!(lines_of(&builds)?.is_empty(), "nothing is built");
    assert_eq!(systemctl_calls(&calls)?, Vec::<String>::new(), "no unit is restarted");
    Ok(())
}

#[tokio::test]
async fn rebuild_forced_builds_and_restarts_at_once_past_a_blocker() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    fake_podman(&bin, &bin.join("podman.log"), &format!("main-{}", short(&target)))?;
    let state = Arc::new(FakeDaemon::default());
    state
        .blockers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(RestartBlocker::Run { task: TASK.parse()? });
    // A rebuild that waited for this blocker would not answer within the test's wait.
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(home.join("agent.sock"))?,
        Arc::clone(&state),
    ));
    let (_service, socket) = start_service_for_forced_rebuild(&root, &home, &bin, &build).await?;
    let reply = ask_long(&socket, FORCED_REBUILD).await;
    stop(daemon).await?;
    let reply = reply?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert_eq!(
        lines_of(&builds)?,
        vec![format!("{IMAGE}:main-{}", short(&target))],
        "the forced rebuild builds the new commit first"
    );
    assert_eq!(
        state.checks_before_status(),
        Some(0),
        "a forced rebuild asks no blocker before it restarts"
    );
    assert_eq!(
        systemctl_calls(&calls)?,
        vec!["--user restart team-agents-daemon.service".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn rebuild_client_with_force_sends_the_force_mode() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let bin = root.join("bin");
    let calls = bin.join("calls.log");
    fake_systemctl(&bin, &calls)?;
    let builds = bin.join("builds.log");
    let build = fake_build(&bin, &builds)?;
    let (origin, _clone) = origin_and_clone(&root)?;
    let target = advance_origin(&origin, "two\n")?;
    fake_podman(&bin, &bin.join("podman.log"), &format!("main-{}", short(&target)))?;
    let (_service, _socket) = start_service_for_rebuild(&root, &home, &bin, &build).await?;
    let output = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("rebuild")
        .arg("--force")
        .arg("--config")
        .arg(root.join("hostctl.toml"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .kill_on_drop(true)
        .output()
        .await?;
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("force is not allowed"), "{stdout}");
    assert!(lines_of(&builds)?.is_empty(), "nothing is built");
    Ok(())
}
