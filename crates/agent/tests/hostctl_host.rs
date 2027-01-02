//! `agent hostctl host`: the service answers the host report while another request holds the slot, refuses a second
//! host request while one gathers, audits a supervisor's host request into the room and not a human's, and takes its
//! service lines from `systemctl show`.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Command as DaemonCommand, Frame, Reply, Request, Response, RoomRequest};
use tempfile::{TempDir, tempdir};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::time::timeout;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Root key of the fixture's private owner credential.
const OWNER_TOKEN: &str = "owner-invented-initial";

/// Private credential of the fixture's `pilot` supervisor.
const PILOT_TOKEN: &str = "pilot-invented-token";

/// The configuration of the fixture: every key, with the socket in `dir` and the `AGENTS_HOME`.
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

/// The minimal valid `agents.toml` with the supervisor `pilot`.
fn minimal_agents_toml() -> String {
    r#"[control]
require_token = true

[sandbox]
mode = "full"

[supervisors.pilot]
cli = "claude"
"#
    .to_owned()
}

/// Writes a private fixture credential.
fn write_token(path: &Path, token: &str) -> Result<(), TestError> {
    std::fs::write(path, token)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// A root directory with an agents home, a service directory and the configuration.
struct Fixture {
    /// Keeps the temporary directory alive for the whole test.
    _dir: TempDir,
    /// The `AGENTS_HOME`.
    home: PathBuf,
    /// The directory of the server, `hostctl.toml` and the fake `systemctl`.
    root: PathBuf,
    /// The socket the service listens on.
    socket: PathBuf,
    /// The log of the fake `systemctl`.
    systemctl_log: PathBuf,
}

/// Creates the fixture's directories and `hostctl.toml`, with no service running yet.
fn fixture() -> Result<Fixture, TestError> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let service = root.join("service");
    let bin = root.join("bin");
    let systemctl_log = bin.join("calls.log");
    let systemctl = bin.join("systemctl");

    std::fs::create_dir_all(&bin)?;
    std::fs::write(
        &systemctl,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\nfor a in \"$@\"; do case $a in --property*) exit 0;; esac; done\nexit 0\n",
            log = systemctl_log.to_string_lossy(),
        ),
    )?;
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755))?;

    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("pilot".parse::<SupervisorName>()?, PILOT_TOKEN.to_owned());
    let supervisors = home.join("supervisors");
    std::fs::create_dir_all(supervisors.join("pilot"))?;
    write_token(&supervisors.join("pilot").join("token"), PILOT_TOKEN)?;
    write_token(&home.join("control.token"), OWNER_TOKEN)?;

    std::fs::write(root.join("hostctl.toml"), configuration(&service, &home))?;
    Ok(Fixture {
        _dir: dir,
        home,
        root,
        socket: service.join("hostctl.sock"),
        systemctl_log,
    })
}

/// Waits until the service has created its private host credential and returns it.
async fn wait_for_host_token(home: &Path) -> Result<String, TestError> {
    timeout(IO_TIMEOUT, async {
        loop {
            if let Ok(text) = std::fs::read_to_string(home.join("hostctl.token"))
                && !text.trim().is_empty()
            {
                return Ok::<String, TestError>(text.trim().to_owned());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

/// True once the service accepts a connection on `socket` and the socket's mode is 0600.
async fn serves_privately(socket: &Path) -> bool {
    UnixStream::connect(socket).await.is_ok()
        && std::fs::metadata(socket).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
}

/// Starts `agent hostctl serve` for `fixture` with the fake `systemctl` first on its `PATH`, and waits until its
/// socket accepts connections; the child is killed when the handle is dropped.
async fn start_service(fixture: &mut Fixture) -> Result<Child, TestError> {
    let bin = fixture.root.join("bin");
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(fixture.root.join("hostctl.toml"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .current_dir(&fixture.root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&fixture.socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(child)
}

/// Sends one request line and reads its reply and EOF: the audit after the reply finishes the connection.
async fn ask_until_closed(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    timeout(LONG_TIMEOUT, async {
        let stream = UnixStream::connect(socket).await?;
        let (reader, mut writer) = stream.into_split();
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut reader = BufReader::new(reader);
        let mut reply = String::new();
        reader.read_line(&mut reply).await?;
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await?;
        if !rest.is_empty() {
            return Err(format!("unexpected bytes after the reply: {rest:?}").into());
        }
        Ok::<HostReply, TestError>(serde_json::from_str(&reply)?)
    })
    .await?
}

/// Sends one request line to the service's socket and reads its one reply line, waiting up to `within`.
async fn ask_within(socket: &Path, line: &str, within: Duration) -> Result<HostReply, TestError> {
    timeout(within, async {
        let stream = UnixStream::connect(socket).await?;
        let (reader, mut writer) = stream.into_split();
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut reply = String::new();
        BufReader::new(reader).read_line(&mut reply).await?;
        Ok::<HostReply, TestError>(serde_json::from_str(&reply)?)
    })
    .await?
}

/// Sends one request line to the service's socket and reads its one reply line.
async fn ask(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    ask_within(socket, line, IO_TIMEOUT).await
}

/// Sends one request line to the service's socket and reads its one reply line, waiting up to
/// `RESTART_TIMEOUT` for a restart's own waiting.
const LONG_TIMEOUT: Duration = Duration::from_secs(60);

/// Sends one long-running request line and reads its one reply line.
async fn ask_long(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    ask_within(socket, line, LONG_TIMEOUT).await
}

/// Runs `agent hostctl host --config` as the human of the fixture's host token, and returns the exit code and the
/// standard output.
async fn run_host_client(fixture: &Fixture) -> Result<(Option<i32>, String), TestError> {
    run_host_client_in(fixture, None).await
}

/// Runs `agent hostctl host --config` as `supervisor` (asking its credential directory), or as the human when
/// `supervisor` is nothing.
async fn run_host_client_in(fixture: &Fixture, supervisor: Option<&str>) -> Result<(Option<i32>, String), TestError> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .arg("host")
        .arg("--config")
        .arg(fixture.root.join("hostctl.toml"))
        .arg("--socket")
        .arg(&fixture.socket)
        .current_dir(&fixture.root)
        .kill_on_drop(true);
    if let Some(supervisor) = supervisor {
        let directory = fixture.home.join("supervisors").join(supervisor);
        command.env("AGENT_SUPERVISOR_DIR", directory);
    }
    let output = timeout(IO_TIMEOUT, command.output()).await??;
    Ok((output.status.code(), String::from_utf8(output.stdout)?))
}

/// The calls the fake `systemctl` recorded in its log; none when it was never called.
fn systemctl_calls(fixture: &Fixture) -> Result<Vec<String>, TestError> {
    match std::fs::read_to_string(&fixture.systemctl_log) {
        Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(source.into()),
    }
}

/// One owner `HostAction` room audit request the fake owner kept.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Audit {
    /// Supervisor the daemon named as the actor.
    supervisor: String,
    /// Host verb of the audited request.
    verb: String,
    /// Detail text of the audited host operation.
    detail: Option<String>,
    /// Outcome of the audited host operation.
    outcome: HostOutcome,
}

/// Answers the fake owner's connections, keeping every `HostAction` audit request in `capture`.
async fn serve_owner_connection(stream: UnixStream, capture: Arc<Mutex<Vec<Audit>>>) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
        let (request, format) = Request::from_line_negotiated(&line)?;
        let reply = match request.command {
            DaemonCommand::Status(_) => Reply::Teams { teams: vec![] },
            DaemonCommand::RestartCheck => Reply::RestartCheck { blockers: vec![] },
            DaemonCommand::Room(RoomRequest::HostAction {
                supervisor,
                verb,
                mode: _,
                outcome,
                detail,
            }) => {
                capture.lock().map_err(|error| error.to_string())?.push(Audit {
                    supervisor: supervisor.to_string(),
                    verb: verb.name().to_owned(),
                    outcome,
                    detail: detail.map(|text| text.as_str().to_owned()),
                });
                Reply::Room {
                    entries: vec![],
                    more: false,
                }
            }
            other => return Err(format!("unexpected fake-owner command: {other:?}").into()),
        };
        writer
            .write_all(
                Frame::Response(Response::ok(request.id, reply))
                    .to_line_for(format)?
                    .as_bytes(),
            )
            .await?;
    }
    Ok(())
}

/// Serves the fake owner until aborted, keeping the listeners' connections going.
async fn serve_owner(listener: UnixListener, capture: Arc<Mutex<Vec<Audit>>>) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(serve_owner_connection(stream, Arc::clone(&capture)));
    }
}

/// A fake owner running, and the captured audit entries.
struct Owner {
    /// Keeps the temporary directory alive for the whole test.
    _dir: TempDir,
    /// The fake owner's task, aborted when the test ends with it in hand or on drop.
    task: tokio::task::JoinHandle<Result<(), TestError>>,
    /// The audit entries the fake owner captured so far.
    capture: Arc<Mutex<Vec<Audit>>>,
}

impl Owner {
    /// Starts the fake owner on the agents home's daemon socket.
    fn start(home: &Path) -> Result<Owner, TestError> {
        let capture = Arc::new(Mutex::new(Vec::new()));
        let listener = UnixListener::bind(home.join("agent.sock"))?;
        let task = tokio::spawn(serve_owner(listener, Arc::clone(&capture)));
        Ok(Owner {
            _dir: TempDir::new()?,
            task,
            capture,
        })
    }

    /// A copy of the audit entries captured so far.
    fn captured(&self) -> Result<Vec<Audit>, TestError> {
        Ok(self.capture.lock().map_err(|error| error.to_string())?.clone())
    }

    /// Stops the fake owner and joins it: only its own cancellation is accepted.
    async fn stop(mut self) -> Result<(), TestError> {
        self.task.abort();
        let task = std::mem::replace(&mut self.task, tokio::task::spawn(std::future::pending()));
        match task.await {
            Ok(result) => result,
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Answers the real daemon protocol for a fake daemon that says a restart is blocked until `cleared` is set.
async fn serve_daemon_connection(
    stream: UnixStream,
    cleared: Arc<AtomicBool>,
    restart_checks: Arc<AtomicUsize>,
) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
        let (request, format) = Request::from_line_negotiated(&line)?;
        let reply = match request.command {
            DaemonCommand::Status(_) => Reply::Teams { teams: vec![] },
            DaemonCommand::RestartCheck => {
                restart_checks.fetch_add(1, Ordering::SeqCst);
                if cleared.load(Ordering::SeqCst) {
                    Reply::RestartCheck { blockers: vec![] }
                } else {
                    Reply::RestartCheck {
                        blockers: vec![agent_core::decide::restart::RestartBlocker::Harness {
                            round: "round-20261111-153001-q1w2".parse()?,
                            obligation: agent_core::decide::wait::Obligation::Gate,
                        }],
                    }
                }
            }
            other => return Err(format!("unexpected fake-daemon command: {other:?}").into()),
        };
        writer
            .write_all(
                Frame::Response(Response::ok(request.id, reply))
                    .to_line_for(format)?
                    .as_bytes(),
            )
            .await?;
    }
    Ok(())
}

/// Serves the fake daemon until aborted.
async fn serve_daemon(
    listener: UnixListener,
    cleared: Arc<AtomicBool>,
    restart_checks: Arc<AtomicUsize>,
) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(serve_daemon_connection(
            stream,
            Arc::clone(&cleared),
            Arc::clone(&restart_checks),
        ));
    }
}

/// A host request under the host credential, once the service has made it; `from` is free text.
async fn host_request(fixture: &Fixture) -> Result<String, TestError> {
    Ok(format!(
        r#"{{"verb":"host","from":"host","token":"{}"}}"#,
        wait_for_host_token(&fixture.home).await?
    ))
}

/// A restart request under the host credential, in the waiting mode.
async fn restart_request(fixture: &Fixture) -> Result<String, TestError> {
    Ok(format!(
        r#"{{"verb":"restart","from":"host","token":"{}"}}"#,
        wait_for_host_token(&fixture.home).await?
    ))
}

#[tokio::test]
async fn host_is_answered_while_a_rebuild_holds_the_slot() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let cleared = Arc::new(AtomicBool::new(false));
    let restart_checks = Arc::new(AtomicUsize::new(0));
    let daemon = tokio::spawn(serve_daemon(
        UnixListener::bind(fixture.home.join("agent.sock"))?,
        Arc::clone(&cleared),
        Arc::clone(&restart_checks),
    ));
    let mut service = start_service(&mut fixture).await?;
    let restart = tokio::spawn({
        let socket = fixture.socket.clone();
        let request = restart_request(&fixture).await?;
        async move { ask_long(&socket, &request).await }
    });
    timeout(IO_TIMEOUT, async {
        while restart_checks.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;

    let reply = ask_long(&fixture.socket, &host_request(&fixture).await?).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(reply.text.contains("load: 1m "), "{}", reply.text);
    assert!(reply.text.contains("services:"), "{}", reply.text);

    let held = ask(&fixture.socket, &restart_request(&fixture).await?).await?;
    assert_eq!(held.outcome, HostOutcome::Refused, "{}", held.text);
    assert!(held.text.contains("restart"), "{}", held.text);

    cleared.store(true, Ordering::SeqCst);
    let restart = restart.await??;
    assert_eq!(restart.outcome, HostOutcome::Done, "{}", restart.text);
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;
    Owner::stop_on(daemon).await?;
    Ok(())
}

impl Owner {
    /// Stops a task handle that was already moved out of the owner struct.
    async fn stop_on(task: tokio::task::JoinHandle<Result<(), TestError>>) -> Result<(), TestError> {
        task.abort();
        match task.await {
            Ok(result) => result,
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[tokio::test]
async fn a_second_host_request_while_one_gathers_is_refused() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    // The fake systemctl sleeps 3 seconds before its show answers, so the first host request is still gathering.
    let bin = fixture.root.join("bin");
    let slow = bin.join("systemctl.slow");
    std::fs::write(
        &slow,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\nsleep 3\n",
            log = fixture.systemctl_log.to_string_lossy(),
        ),
    )?;
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755))?;
    std::fs::write(
        bin.join("systemctl"),
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", slow.to_string_lossy()),
    )?;
    std::fs::set_permissions(bin.join("systemctl"), std::fs::Permissions::from_mode(0o755))?;

    let mut service = start_service(&mut fixture).await?;
    let first = tokio::spawn({
        let socket = fixture.socket.clone();
        let request = host_request(&fixture).await?;
        async move { ask_long(&socket, &request).await }
    });
    timeout(IO_TIMEOUT, async {
        while systemctl_calls(&fixture).is_ok_and(|calls| calls.is_empty()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;

    let second = ask(&fixture.socket, &host_request(&fixture).await?).await?;
    assert_eq!(second.outcome, HostOutcome::Refused, "{}", second.text);
    assert_eq!(
        second.text, "refused: a host request is running; ask again when it is done",
        "{}",
        second.text
    );

    let code = run_host_client(&fixture).await?;
    assert_eq!(code.0, Some(75), "{}", code.1);

    let first = first.await??;
    assert_eq!(first.outcome, HostOutcome::Done, "{}", first.text);
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;
    Ok(())
}

#[tokio::test]
async fn the_services_come_from_systemctl_show() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    // The fake systemctl answers a show with the state and the timestamp the service reads.
    let bin = fixture.root.join("bin");
    let responder = bin.join("systemctl.responder");
    std::fs::write(
        &responder,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\necho ActiveState=active\necho ActiveEnterTimestamp='Fri 2027-01-01 12:34:56 CET'\n",
            log = fixture.systemctl_log.to_string_lossy(),
        ),
    )?;
    std::fs::set_permissions(&responder, std::fs::Permissions::from_mode(0o755))?;
    std::fs::write(
        bin.join("systemctl"),
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", responder.to_string_lossy()),
    )?;
    std::fs::set_permissions(bin.join("systemctl"), std::fs::Permissions::from_mode(0o755))?;

    let mut service = start_service(&mut fixture).await?;
    let reply = ask_long(&fixture.socket, &host_request(&fixture).await?).await?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;

    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        reply
            .text
            .contains("team-agents-daemon.service active since Fri 2027-01-01 12:34:56 CET"),
        "{}",
        reply.text
    );
    assert_eq!(
        systemctl_calls(&fixture)?,
        vec!["--user show team-agents-daemon.service --property=ActiveState,ActiveEnterTimestamp".to_owned()]
    );
    Ok(())
}

#[tokio::test]
async fn a_supervisors_host_request_is_written_to_the_room() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let owner = Owner::start(&fixture.home)?;
    let mut service = start_service(&mut fixture).await?;
    ask_until_closed(
        &fixture.socket,
        r#"{"verb":"host","from":"pilot","token":"pilot-invented-token"}"#,
    )
    .await?;
    let audits = owner.captured()?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;
    owner.stop().await?;

    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].supervisor, "pilot");
    assert_eq!(audits[0].verb, "host");
    assert_eq!(audits[0].outcome, HostOutcome::Done);
    assert!(
        audits[0]
            .detail
            .as_ref()
            .is_some_and(|detail| detail.contains("load: 1m ")),
        "{:?}",
        audits[0].detail
    );
    Ok(())
}

#[tokio::test]
async fn a_humans_host_request_is_not_written_to_the_room() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let owner = Owner::start(&fixture.home)?;
    let mut service = start_service(&mut fixture).await?;
    let reply = ask_until_closed(
        &fixture.socket,
        &format!(
            r#"{{"verb":"host","from":"host","token":"{}"}}"#,
            wait_for_host_token(&fixture.home).await?
        ),
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let audits = owner.captured()?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;
    owner.stop().await?;

    assert!(audits.is_empty(), "{audits:?}");
    Ok(())
}
