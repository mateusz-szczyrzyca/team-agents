//! Room-entry deduplication for supervisor status requests of the host service.
//!
//! A real `agent hostctl serve` process runs against a fake owner daemon at `AGENTS_HOME/agent.sock` that captures
//! every owner `HostAction` room audit request and can hold the first status query to keep the service's single-flight
//! slot busy. The tests assert how many room entries a sequence of supervisor requests writes, while answers and the
//! hostctl log stay complete.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply, RestartMode};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Command as DaemonCommand, Frame, Reply, Request, Response, RoomRequest};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Root key of the fixture's private owner credential.
const OWNER_TOKEN: &str = "owner-invented-initial";

/// Private credential of the fixture's `pilot` supervisor.
const PILOT_TOKEN: &str = "pilot-invented-token";

/// Private credential of the fixture's `second` supervisor.
const SECOND_TOKEN: &str = "second-invented-token";

/// The fake owner answers every status query normally.
const NORMAL_REPLY: u8 = 0;

/// The fake owner answers a restart check with `Reply::Teams`, which `status` cannot read.
const WRONG_TEAMS_REPLY: u8 = 1;

/// The fake owner answers a restart check with `Reply::Applied`, another wrong reply with its own reason text.
const WRONG_APPLIED_REPLY: u8 = 2;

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

/// The minimal valid `agents.toml` with supervisors `pilot` and `second`.
fn minimal_agents_toml() -> String {
    r#"[control]
require_token = true

[sandbox]
mode = "full"

[supervisors.pilot]
cli = "claude"

[supervisors.second]
cli = "codex"
"#
    .to_owned()
}

/// Writes a private fixture credential.
fn write_token(path: &Path, token: &str) -> Result<(), TestError> {
    std::fs::write(path, token)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Writes private supervisor token files with distinct invented values.
fn write_supervisor_tokens(agents_home: &Path, tokens: &BTreeMap<SupervisorName, String>) -> Result<(), TestError> {
    let supervisors_dir = agents_home.join("supervisors");
    std::fs::create_dir_all(&supervisors_dir)?;
    for (name, token) in tokens {
        let credential_dir = supervisors_dir.join(name.as_str());
        std::fs::create_dir_all(&credential_dir)?;
        write_token(&credential_dir.join("token"), token)?;
    }
    Ok(())
}

/// True once the service accepts a connection on `socket` and the socket's mode is 0600.
async fn serves_privately(socket: &Path) -> bool {
    UnixStream::connect(socket).await.is_ok()
        && std::fs::metadata(socket).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
}

/// One owner `HostAction` request captured before its successful room acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CapturedRequest {
    /// Credential supplied to the owner listener.
    token: String,
    /// Canonical supervisor identity of the audit request.
    supervisor: String,
    /// Host verb of the audited request.
    verb: String,
    /// Restart mode of the audited request, absent for other verbs.
    mode: Option<String>,
    /// Outcome of the audited host operation.
    outcome: HostOutcome,
    /// Detail text of the audited host operation, absent when the reply was empty.
    detail: Option<String>,
}

/// Writes a supervisor request line with `verb` and the credential `token`.
fn status_request(supervisor: &str, token: &str) -> String {
    format!(r#"{{"verb":"status","from":"{supervisor}","token":"{token}"}}"#)
}

/// Writes a supervisor restart request line with the credential `token`.
fn restart_request(supervisor: &str, token: &str) -> String {
    format!(r#"{{"verb":"restart","from":"{supervisor}","token":"{token}"}}"#)
}

/// The first line of `detail`, up to the first newline, or the empty text when absent.
fn first_line(detail: Option<&str>) -> &str {
    let text = detail.unwrap_or("");
    text.split_once('\n').map_or(text, |(line, _)| line)
}

/// Answers one connection of the fake owner until the client closes it.
async fn serve_owner_connection(
    stream: UnixStream,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
    first_held: Arc<AtomicBool>,
    mode: Arc<AtomicU8>,
) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
        let (request, format) = Request::from_line_negotiated(&line)?;
        if matches!(&request.command, DaemonCommand::Status(_))
            && let Some((received, release)) = &hold
            && !first_held.swap(true, Ordering::SeqCst)
        {
            received.notify_one();
            release.notified().await;
        }
        let reply = match request.command {
            DaemonCommand::Status(_) => Reply::Teams { teams: vec![] },
            DaemonCommand::RestartCheck => match mode.load(Ordering::SeqCst) {
                WRONG_TEAMS_REPLY => Reply::Teams { teams: vec![] },
                WRONG_APPLIED_REPLY => Reply::Applied {
                    tasks: vec![],
                    entry: None,
                },
                _ => Reply::RestartCheck { blockers: vec![] },
            },
            DaemonCommand::Room(RoomRequest::HostAction {
                supervisor,
                verb,
                mode,
                outcome,
                detail,
            }) => {
                let token = request.token.ok_or("owner audit lacks a credential")?;
                if detail.as_ref().is_some_and(|text| text.as_str().is_empty()) {
                    return Err("present audit detail must describe the outcome".into());
                }
                capture
                    .lock()
                    .map_err(|error| error.to_string())?
                    .push(CapturedRequest {
                        token: token.expose().to_owned(),
                        supervisor: supervisor.to_string(),
                        verb: verb.name().to_owned(),
                        mode: mode.map(|value| match value {
                            RestartMode::Wait => "wait".to_owned(),
                            RestartMode::Force => "force".to_owned(),
                        }),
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
        let response = Response::ok(request.id, reply);
        let line = Frame::Response(response).to_line_for(format)?;
        writer.write_all(line.as_bytes()).await?;
    }
    Ok(())
}

/// Answers real daemon protocol lines for the fake owner, retaining every `HostAction` audit request.
async fn serve_owner(
    listener: UnixListener,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
    mode: Arc<AtomicU8>,
) -> Result<(), TestError> {
    let first_held = Arc::new(AtomicBool::new(false));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                while let Some(finished) = connections.try_join_next() {
                    finished??;
                }
                connections.spawn(serve_owner_connection(
                    stream,
                    Arc::clone(&capture),
                    hold.clone(),
                    Arc::clone(&first_held),
                    Arc::clone(&mode),
                ));
            }
            Some(finished) = connections.join_next(), if !connections.is_empty() => {
                finished??;
            }
        }
    }
}

/// Owns the service child and fake owner task until explicit bounded cleanup.
struct StatusRoomFixture {
    /// Real temporary host service, killed on drop after a failed assertion.
    child: Child,
    /// Fake owner listener task, aborted on drop and explicitly joined on success.
    server: JoinHandle<Result<(), TestError>>,
}

impl StatusRoomFixture {
    /// Stops the fake owner and the service and observes their termination.
    async fn shutdown(mut self) -> Result<(), TestError> {
        self.server.abort();
        let server = timeout(IO_TIMEOUT, &mut self.server).await?;
        self.child.start_kill()?;
        timeout(IO_TIMEOUT, self.child.wait()).await??;
        match server {
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(error.into()),
            Ok(result) => result,
        }
    }
}

impl Drop for StatusRoomFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// One running host service with its fake owner and captured room entries.
struct StatusRoom {
    /// Keeps the temporary directory alive for the whole test.
    _dir: TempDir,
    /// `AGENTS_HOME` of the service, with its credentials and fake daemon socket.
    home: PathBuf,
    /// Service process and fake owner task.
    fixture: StatusRoomFixture,
    /// The host service socket.
    socket: PathBuf,
    /// The host service request log.
    log: PathBuf,
    /// Room entries captured by the fake owner.
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    /// Notified when the fake owner holds the first status query.
    received: Arc<Notify>,
    /// Releases the held first status query.
    release: Arc<Notify>,
    /// Mode deciding how the fake owner answers restart checks.
    mode: Arc<AtomicU8>,
}

/// Starts the fixture, optionally holding the first status query until `release` is notified.
async fn start_status_room(hold_first_status: bool) -> Result<StatusRoom, TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("pilot".parse()?, PILOT_TOKEN.to_owned());
    tokens.insert("second".parse()?, SECOND_TOKEN.to_owned());
    write_supervisor_tokens(&home, &tokens)?;
    write_token(&home.join("control.token"), OWNER_TOKEN)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mode = Arc::new(AtomicU8::new(NORMAL_REPLY));
    let hold = hold_first_status.then(|| (Arc::clone(&received), Arc::clone(&release)));
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let server = tokio::spawn(serve_owner(listener, Arc::clone(&capture), hold, Arc::clone(&mode)));

    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, &home))?;
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let fixture = StatusRoomFixture { child, server };
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(StatusRoom {
        _dir: dir,
        home,
        fixture,
        socket,
        log: service.join("hostctl.log"),
        capture,
        received,
        release,
        mode,
    })
}

/// Waits until the service has created its private host recovery credential and returns it.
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

/// Sends a host-authenticated status request that holds the service slot until `room.release` is notified.
async fn hold_service_slot(room: &StatusRoom) -> Result<JoinHandle<Result<HostReply, TestError>>, TestError> {
    let host_token = wait_for_host_token(&room.home).await?;
    let socket = room.socket.clone();
    let request = status_request("host", &host_token);
    let task = tokio::spawn(async move { ask_until_closed(&socket, &request).await });
    timeout(IO_TIMEOUT, room.received.notified()).await?;
    Ok(task)
}

/// Sends one request line and reads its reply, waiting for the service to close the connection after its room audit.
async fn ask_until_closed(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    timeout(IO_TIMEOUT, async {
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

/// A copy of the room entries captured so far.
fn captured(capture: &Mutex<Vec<CapturedRequest>>) -> Result<Vec<CapturedRequest>, TestError> {
    Ok(capture.lock().map_err(|error| error.to_string())?.clone())
}

/// Releases the held slot request and checks that it was answered normally.
async fn release_held_status(
    room: &StatusRoom,
    held: JoinHandle<Result<HostReply, TestError>>,
) -> Result<(), TestError> {
    room.release.notify_one();
    let reply = held.await??;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    Ok(())
}

#[tokio::test]
async fn repeated_refused_status_requests_make_one_room_entry() -> Result<(), TestError> {
    let room = start_status_room(true).await?;
    let held = hold_service_slot(&room).await?;

    let first = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    let second = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    let third = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;

    assert_eq!(first.outcome, HostOutcome::Refused, "{}", first.text);
    assert_eq!(second, first);
    assert_eq!(third, first);
    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].supervisor, "pilot");
    assert_eq!(entries[0].verb, "status");
    assert_eq!(entries[0].outcome, HostOutcome::Refused);

    let log = std::fs::read_to_string(&room.log)?;
    let logged = log
        .lines()
        .filter(|line| {
            line.contains("verb=status") && line.contains("from=\"pilot\"") && line.contains("outcome=refused")
        })
        .count();
    assert_eq!(logged, 3, "{log}");

    release_held_status(&room, held).await?;
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_changed_status_outcome_is_written_again() -> Result<(), TestError> {
    let room = start_status_room(true).await?;
    let held = hold_service_slot(&room).await?;

    let refused = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    let repeated = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(refused.outcome, HostOutcome::Refused, "{}", refused.text);
    assert_eq!(repeated, refused);
    assert_eq!(captured(&room.capture)?.len(), 1);

    release_held_status(&room, held).await?;
    let done = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(done.outcome, HostOutcome::Done, "{}", done.text);

    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[0].outcome, HostOutcome::Refused);
    assert_eq!(entries[1].outcome, HostOutcome::Done);
    assert!(
        entries
            .iter()
            .all(|entry| entry.supervisor == "pilot" && entry.verb == "status")
    );
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn status_requests_of_two_supervisors_are_counted_apart() -> Result<(), TestError> {
    let room = start_status_room(true).await?;
    let held = hold_service_slot(&room).await?;

    let pilot = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    let second = ask_until_closed(&room.socket, &status_request("second", SECOND_TOKEN)).await?;
    assert_eq!(pilot.outcome, HostOutcome::Refused, "{}", pilot.text);
    assert_eq!(second.outcome, HostOutcome::Refused, "{}", second.text);

    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.supervisor.as_str())
            .collect::<Vec<_>>(),
        vec!["pilot", "second"]
    );
    release_held_status(&room, held).await?;
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn every_restart_request_is_still_written() -> Result<(), TestError> {
    let room = start_status_room(true).await?;
    let held = hold_service_slot(&room).await?;

    let first = ask_until_closed(&room.socket, &restart_request("pilot", PILOT_TOKEN)).await?;
    let second = ask_until_closed(&room.socket, &restart_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(first.outcome, HostOutcome::Refused, "{}", first.text);
    assert_eq!(second, first);

    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(
        entries.iter().all(|entry| entry.supervisor == "pilot"
            && entry.verb == "restart"
            && entry.outcome == HostOutcome::Refused),
        "{entries:?}"
    );
    release_held_status(&room, held).await?;
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_changed_status_first_line_is_written_again() -> Result<(), TestError> {
    let room = start_status_room(false).await?;

    room.mode.store(WRONG_TEAMS_REPLY, Ordering::SeqCst);
    let first = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    let repeated = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(first.outcome, HostOutcome::Failed, "{}", first.text);
    assert_eq!(repeated, first);
    assert_eq!(captured(&room.capture)?.len(), 1);

    room.mode.store(WRONG_APPLIED_REPLY, Ordering::SeqCst);
    let changed = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(changed.outcome, HostOutcome::Failed, "{}", changed.text);
    assert_ne!(first.text, changed.text);

    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[0].outcome, HostOutcome::Failed);
    assert_eq!(entries[1].outcome, HostOutcome::Failed);
    assert_ne!(
        first_line(entries[0].detail.as_deref()),
        first_line(entries[1].detail.as_deref()),
        "{entries:?}"
    );
    room.fixture.shutdown().await?;
    Ok(())
}

/// Answers one owner connection holding the first `HostAction` audit until `release` is notified.
async fn serve_owner_connection_holding_audit(
    stream: UnixStream,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    hold: (Arc<Notify>, Arc<Notify>),
    first_held: Arc<AtomicBool>,
) -> Result<(), TestError> {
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
                mode,
                outcome,
                detail,
            }) => {
                let token = request.token.ok_or("owner audit lacks a credential")?;
                if detail.as_ref().is_some_and(|text| text.as_str().is_empty()) {
                    return Err("present audit detail must describe the outcome".into());
                }
                capture
                    .lock()
                    .map_err(|error| error.to_string())?
                    .push(CapturedRequest {
                        token: token.expose().to_owned(),
                        supervisor: supervisor.to_string(),
                        verb: verb.name().to_owned(),
                        mode: mode.map(|value| match value {
                            RestartMode::Wait => "wait".to_owned(),
                            RestartMode::Force => "force".to_owned(),
                        }),
                        outcome,
                        detail: detail.map(|text| text.as_str().to_owned()),
                    });
                if !first_held.swap(true, Ordering::SeqCst) {
                    hold.0.notify_one();
                    hold.1.notified().await;
                }
                Reply::Room {
                    entries: vec![],
                    more: false,
                }
            }
            other => return Err(format!("unexpected fake-owner command: {other:?}").into()),
        };
        let response = Response::ok(request.id, reply);
        let line = Frame::Response(response).to_line_for(format)?;
        writer.write_all(line.as_bytes()).await?;
    }
    Ok(())
}

/// Answers real daemon protocol lines for the fake owner, holding the first `HostAction` audit until released.
async fn serve_owner_holding_audit(
    listener: UnixListener,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    received: Arc<Notify>,
    release: Arc<Notify>,
) -> Result<(), TestError> {
    let hold = (received, release);
    let first_held = Arc::new(AtomicBool::new(false));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                while let Some(finished) = connections.try_join_next() {
                    finished??;
                }
                connections.spawn(serve_owner_connection_holding_audit(
                    stream,
                    Arc::clone(&capture),
                    hold.clone(),
                    Arc::clone(&first_held),
                ));
            }
            Some(finished) = connections.join_next(), if !connections.is_empty() => {
                finished??;
            }
        }
    }
}

/// Starts the fixture whose fake owner holds the first `HostAction` audit until `release` is notified.
async fn start_status_room_holding_audit() -> Result<StatusRoom, TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("pilot".parse()?, PILOT_TOKEN.to_owned());
    tokens.insert("second".parse()?, SECOND_TOKEN.to_owned());
    write_supervisor_tokens(&home, &tokens)?;
    write_token(&home.join("control.token"), OWNER_TOKEN)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mode = Arc::new(AtomicU8::new(NORMAL_REPLY));
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let server = tokio::spawn(serve_owner_holding_audit(
        listener,
        Arc::clone(&capture),
        Arc::clone(&received),
        Arc::clone(&release),
    ));

    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, &home))?;
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let fixture = StatusRoomFixture { child, server };
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(StatusRoom {
        _dir: dir,
        home,
        fixture,
        socket,
        log: service.join("hostctl.log"),
        capture,
        received,
        release,
        mode,
    })
}

#[tokio::test]
async fn a_failed_status_audit_is_retried_and_written_when_the_room_recovers() -> Result<(), TestError> {
    let room = start_status_room(false).await?;
    std::fs::remove_file(room.home.join("control.token"))?;

    let first = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(first.outcome, HostOutcome::Done, "{}", first.text);
    assert_eq!(captured(&room.capture)?.len(), 0);

    write_token(&room.home.join("control.token"), OWNER_TOKEN)?;
    let second = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(second, first);
    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].supervisor, "pilot");
    assert_eq!(entries[0].verb, "status");
    assert_eq!(entries[0].outcome, HostOutcome::Done);

    let third = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(third, first);
    assert_eq!(captured(&room.capture)?.len(), 1);
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_identical_status_requests_write_one_room_entry() -> Result<(), TestError> {
    let room = start_status_room_holding_audit().await?;
    let socket = room.socket.clone();
    let first = tokio::spawn(async move { ask_until_closed(&socket, &status_request("pilot", PILOT_TOKEN)).await });
    timeout(IO_TIMEOUT, room.received.notified()).await?;

    let second = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(second.outcome, HostOutcome::Done, "{}", second.text);
    assert_eq!(captured(&room.capture)?.len(), 1);

    room.release.notify_one();
    let first_reply = first.await??;
    assert_eq!(first_reply.outcome, HostOutcome::Done, "{}", first_reply.text);
    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].supervisor, "pilot");
    assert_eq!(entries[0].verb, "status");
    assert_eq!(entries[0].outcome, HostOutcome::Done);
    room.fixture.shutdown().await?;
    Ok(())
}

/// Answers one owner connection for the overlapping changed-status test: holds the first audit, fails the second,
/// and accepts later audits so a duplicate room entry is captured.
async fn serve_owner_connection_overlapping_failure(
    stream: UnixStream,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    received: Arc<Notify>,
    release: Arc<Notify>,
    audit_index: Arc<AtomicU8>,
    mode: Arc<AtomicU8>,
) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
        let (request, format) = Request::from_line_negotiated(&line)?;
        let reply = match request.command {
            DaemonCommand::Status(_) => Reply::Teams { teams: vec![] },
            DaemonCommand::RestartCheck => match mode.load(Ordering::SeqCst) {
                WRONG_TEAMS_REPLY => Reply::Teams { teams: vec![] },
                WRONG_APPLIED_REPLY => Reply::Applied {
                    tasks: vec![],
                    entry: None,
                },
                _ => Reply::RestartCheck { blockers: vec![] },
            },
            DaemonCommand::Room(RoomRequest::HostAction {
                supervisor,
                verb,
                mode,
                outcome,
                detail,
            }) => {
                let token = request.token.ok_or("owner audit lacks a credential")?;
                if detail.as_ref().is_some_and(|text| text.as_str().is_empty()) {
                    return Err("present audit detail must describe the outcome".into());
                }
                let index = audit_index.fetch_add(1, Ordering::SeqCst);
                if index == 1 {
                    // The changed status's audit fails without an answer, as when the room is lost.
                    return Ok(());
                }
                capture
                    .lock()
                    .map_err(|error| error.to_string())?
                    .push(CapturedRequest {
                        token: token.expose().to_owned(),
                        supervisor: supervisor.to_string(),
                        verb: verb.name().to_owned(),
                        mode: mode.map(|value| match value {
                            RestartMode::Wait => "wait".to_owned(),
                            RestartMode::Force => "force".to_owned(),
                        }),
                        outcome,
                        detail: detail.map(|text| text.as_str().to_owned()),
                    });
                if index == 0 {
                    received.notify_one();
                    release.notified().await;
                }
                Reply::Room {
                    entries: vec![],
                    more: false,
                }
            }
            other => return Err(format!("unexpected fake-owner command: {other:?}").into()),
        };
        let response = Response::ok(request.id, reply);
        let line = Frame::Response(response).to_line_for(format)?;
        writer.write_all(line.as_bytes()).await?;
    }
    Ok(())
}

/// Answers real daemon protocol lines for the overlapping changed-status fake owner.
async fn serve_owner_overlapping_failure(
    listener: UnixListener,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    received: Arc<Notify>,
    release: Arc<Notify>,
    mode: Arc<AtomicU8>,
) -> Result<(), TestError> {
    let audit_index = Arc::new(AtomicU8::new(0));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                while let Some(finished) = connections.try_join_next() {
                    finished??;
                }
                connections.spawn(serve_owner_connection_overlapping_failure(
                    stream,
                    Arc::clone(&capture),
                    Arc::clone(&received),
                    Arc::clone(&release),
                    Arc::clone(&audit_index),
                    Arc::clone(&mode),
                ));
            }
            Some(finished) = connections.join_next(), if !connections.is_empty() => {
                finished??;
            }
        }
    }
}

/// Starts the fixture whose fake owner holds the first audit, fails the second, and accepts later audits.
async fn start_status_room_overlapping_failure() -> Result<StatusRoom, TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("pilot".parse()?, PILOT_TOKEN.to_owned());
    tokens.insert("second".parse()?, SECOND_TOKEN.to_owned());
    write_supervisor_tokens(&home, &tokens)?;
    write_token(&home.join("control.token"), OWNER_TOKEN)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mode = Arc::new(AtomicU8::new(NORMAL_REPLY));
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let server = tokio::spawn(serve_owner_overlapping_failure(
        listener,
        Arc::clone(&capture),
        Arc::clone(&received),
        Arc::clone(&release),
        Arc::clone(&mode),
    ));

    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, &home))?;
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let fixture = StatusRoomFixture { child, server };
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(StatusRoom {
        _dir: dir,
        home,
        fixture,
        socket,
        log: service.join("hostctl.log"),
        capture,
        received,
        release,
        mode,
    })
}

#[tokio::test]
async fn overlapping_changed_status_failures_keep_the_held_status_in_flight() -> Result<(), TestError> {
    let room = start_status_room_overlapping_failure().await?;
    room.mode.store(WRONG_TEAMS_REPLY, Ordering::SeqCst);
    let socket = room.socket.clone();
    let first = tokio::spawn(async move { ask_until_closed(&socket, &status_request("pilot", PILOT_TOKEN)).await });
    timeout(IO_TIMEOUT, room.received.notified()).await?;

    room.mode.store(WRONG_APPLIED_REPLY, Ordering::SeqCst);
    let changed = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(changed.outcome, HostOutcome::Failed, "{}", changed.text);
    assert_eq!(captured(&room.capture)?.len(), 1);

    room.mode.store(WRONG_TEAMS_REPLY, Ordering::SeqCst);
    let repeated = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(repeated.outcome, HostOutcome::Failed, "{}", repeated.text);
    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 1, "{entries:?}");

    room.release.notify_one();
    let first_reply = first.await??;
    assert_eq!(first_reply, repeated);
    assert_eq!(captured(&room.capture)?.len(), 1);
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_late_status_ack_does_not_regress_the_last_written_status() -> Result<(), TestError> {
    let room = start_status_room_holding_audit_with_mode().await?;
    room.mode.store(WRONG_TEAMS_REPLY, Ordering::SeqCst);
    let socket = room.socket.clone();
    let first = tokio::spawn(async move { ask_until_closed(&socket, &status_request("pilot", PILOT_TOKEN)).await });
    timeout(IO_TIMEOUT, room.received.notified()).await?;

    room.mode.store(WRONG_APPLIED_REPLY, Ordering::SeqCst);
    let second = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(second.outcome, HostOutcome::Failed, "{}", second.text);
    assert_eq!(captured(&room.capture)?.len(), 2);

    room.release.notify_one();
    let first_reply = first.await??;
    assert_eq!(first_reply.outcome, HostOutcome::Failed, "{}", first_reply.text);
    assert_ne!(first_reply.text, second.text);
    assert_eq!(captured(&room.capture)?.len(), 2);

    let repeated = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(repeated, second);
    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 2, "{entries:?}");
    room.fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_status_changed_back_while_an_older_audit_is_in_flight_is_written_again() -> Result<(), TestError> {
    let room = start_status_room_holding_audit_with_mode().await?;
    room.mode.store(WRONG_TEAMS_REPLY, Ordering::SeqCst);
    let socket = room.socket.clone();
    let first = tokio::spawn(async move { ask_until_closed(&socket, &status_request("pilot", PILOT_TOKEN)).await });
    timeout(IO_TIMEOUT, room.received.notified()).await?;

    room.mode.store(WRONG_APPLIED_REPLY, Ordering::SeqCst);
    let changed = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(changed.outcome, HostOutcome::Failed, "{}", changed.text);
    assert_eq!(captured(&room.capture)?.len(), 2);

    room.mode.store(WRONG_TEAMS_REPLY, Ordering::SeqCst);
    let changed_back = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(changed_back.outcome, HostOutcome::Failed, "{}", changed_back.text);
    let entries = captured(&room.capture)?;
    assert_eq!(entries.len(), 3, "{entries:?}");

    room.release.notify_one();
    let first_reply = first.await??;
    assert_eq!(first_reply, changed_back);
    assert_eq!(captured(&room.capture)?.len(), 3);

    let repeated = ask_until_closed(&room.socket, &status_request("pilot", PILOT_TOKEN)).await?;
    assert_eq!(repeated, changed_back);
    assert_eq!(captured(&room.capture)?.len(), 3);
    room.fixture.shutdown().await?;
    Ok(())
}

/// Answers one owner connection holding the first `HostAction` audit until `release`, with mode-aware daemon answers.
async fn serve_owner_connection_holding_audit_with_mode(
    stream: UnixStream,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    hold: (Arc<Notify>, Arc<Notify>),
    first_held: Arc<AtomicBool>,
    mode: Arc<AtomicU8>,
) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
        let (request, format) = Request::from_line_negotiated(&line)?;
        let reply = match request.command {
            DaemonCommand::Status(_) => Reply::Teams { teams: vec![] },
            DaemonCommand::RestartCheck => match mode.load(Ordering::SeqCst) {
                WRONG_TEAMS_REPLY => Reply::Teams { teams: vec![] },
                WRONG_APPLIED_REPLY => Reply::Applied {
                    tasks: vec![],
                    entry: None,
                },
                _ => Reply::RestartCheck { blockers: vec![] },
            },
            DaemonCommand::Room(RoomRequest::HostAction {
                supervisor,
                verb,
                mode,
                outcome,
                detail,
            }) => {
                let token = request.token.ok_or("owner audit lacks a credential")?;
                if detail.as_ref().is_some_and(|text| text.as_str().is_empty()) {
                    return Err("present audit detail must describe the outcome".into());
                }
                capture
                    .lock()
                    .map_err(|error| error.to_string())?
                    .push(CapturedRequest {
                        token: token.expose().to_owned(),
                        supervisor: supervisor.to_string(),
                        verb: verb.name().to_owned(),
                        mode: mode.map(|value| match value {
                            RestartMode::Wait => "wait".to_owned(),
                            RestartMode::Force => "force".to_owned(),
                        }),
                        outcome,
                        detail: detail.map(|text| text.as_str().to_owned()),
                    });
                if !first_held.swap(true, Ordering::SeqCst) {
                    hold.0.notify_one();
                    hold.1.notified().await;
                }
                Reply::Room {
                    entries: vec![],
                    more: false,
                }
            }
            other => return Err(format!("unexpected fake-owner command: {other:?}").into()),
        };
        let response = Response::ok(request.id, reply);
        let line = Frame::Response(response).to_line_for(format)?;
        writer.write_all(line.as_bytes()).await?;
    }
    Ok(())
}

/// Answers real daemon protocol lines for the mode-aware fake owner, holding the first `HostAction` audit.
async fn serve_owner_holding_audit_with_mode(
    listener: UnixListener,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    received: Arc<Notify>,
    release: Arc<Notify>,
    mode: Arc<AtomicU8>,
) -> Result<(), TestError> {
    let hold = (received, release);
    let first_held = Arc::new(AtomicBool::new(false));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                while let Some(finished) = connections.try_join_next() {
                    finished??;
                }
                connections.spawn(serve_owner_connection_holding_audit_with_mode(
                    stream,
                    Arc::clone(&capture),
                    hold.clone(),
                    Arc::clone(&first_held),
                    Arc::clone(&mode),
                ));
            }
            Some(finished) = connections.join_next(), if !connections.is_empty() => {
                finished??;
            }
        }
    }
}

/// Starts the fixture whose fake owner holds the first `HostAction` audit and answers daemon status by mode.
async fn start_status_room_holding_audit_with_mode() -> Result<StatusRoom, TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("pilot".parse()?, PILOT_TOKEN.to_owned());
    tokens.insert("second".parse()?, SECOND_TOKEN.to_owned());
    write_supervisor_tokens(&home, &tokens)?;
    write_token(&home.join("control.token"), OWNER_TOKEN)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mode = Arc::new(AtomicU8::new(NORMAL_REPLY));
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let server = tokio::spawn(serve_owner_holding_audit_with_mode(
        listener,
        Arc::clone(&capture),
        Arc::clone(&received),
        Arc::clone(&release),
        Arc::clone(&mode),
    ));

    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, &home))?;
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let fixture = StatusRoomFixture { child, server };
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(StatusRoom {
        _dir: dir,
        home,
        fixture,
        socket,
        log: service.join("hostctl.log"),
        capture,
        received,
        release,
        mode,
    })
}
