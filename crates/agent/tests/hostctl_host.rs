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
    /// The fake procfs the service's report reads, written at the fixture's known values.
    procfs: PathBuf,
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
    let procfs = root.join("procfs");
    write_procfs(&procfs)?;
    Ok(Fixture {
        _dir: dir,
        home,
        root,
        procfs,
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
        // The fixture's procfs and the window of about 0: no report of an unreadable cpu section than
        // the one the fake's two equal reads give, and every number in the report is the fixture's,
        // not the real host's (the review's request on this file).
        .env("AGENT_HOSTCTL_PROCFS", fixture.procfs.to_string_lossy().into_owned())
        // The service connects to its own daemon socket: a supervisor redirect in the environment would send
        // the fixtures' service somewhere else entirely.
        .env_remove("AGENT_SUPERVISOR_DIR")
        .env("AGENT_HOSTCTL_SAMPLE_SECONDS", "0")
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
        .env_remove("AGENT_SUPERVISOR_DIR")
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
            DaemonCommand::DrainForRestart { .. } => Reply::DrainForRestart {
                until: agent_core::state::Timestamp::EPOCH,
            },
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
    let cpus = u32::try_from(std::thread::available_parallelism()?.get())?;
    assert_eq!(
        line_starting_with(&reply.text, "load: "),
        Some(format!("load: 1m 50.12 5m 74.50 15m 105.87 · cpus {cpus}")),
        "{}",
        reply.text
    );
    let gib = 1024.0 * 1024.0 * 1024.0;
    assert!(
        line_starting_with(&reply.text, "cpu: not readable").is_some()
            && line_starting_with(
                &reply.text,
                &format!("memory: {:.2} of", (65_720_320.0 - 22_385_000.0) * 1024.0 / gib)
            )
            .is_some()
            && line_starting_with(&reply.text, "disk: ")
                .is_some_and(|line| line.ends_with("on the filesystem of AGENTS_HOME")),
        "{}",
        reply.text
    );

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

/// Starts `agent hostctl serve` like `start_service`, with `envs` added: the injected procfs root, sample window and
/// statvfs target that the fixture asks the service to read instead of the living ones.
async fn start_service_with(fixture: &mut Fixture, envs: &[(&'static str, String)]) -> Result<Child, TestError> {
    let bin = fixture.root.join("bin");
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(fixture.root.join("hostctl.toml"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy()))
        .current_dir(&fixture.root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped());
    for (name, value) in envs {
        command.env(name, value);
    }
    // The service connects to its own daemon socket: a supervisor redirect in the environment would send
    // the fixtures' service somewhere else entirely.
    command.env_remove("AGENT_SUPERVISOR_DIR");
    let child = command.spawn()?;
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&fixture.socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(child)
}

/// Kills `service` and reaps it, then returns `reply` unchanged. The service must be cleaned up on every exit
/// path, not only when the request succeeded: `kill_on_drop` alone sends `SIGKILL` without waiting, so an early
/// `?` would leave the killed child a zombie (the note on `Child::start_kill`).
async fn stop_service(mut service: Child, reply: Result<HostReply, TestError>) -> Result<HostReply, TestError> {
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;
    reply
}

/// Writes the fake procfs files the report reads: a known `stat`, `loadavg` and `meminfo`.
fn write_procfs(dir: &Path) -> Result<(), TestError> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        dir.join("stat"),
        "cpu  100 0 0 700 100 0 0 0 0 0\nprocs_running 5\nprocs_blocked 3\n",
    )?;
    std::fs::write(dir.join("loadavg"), "50.12 74.50 105.87 5/918 21999\n")?;
    std::fs::write(
        dir.join("meminfo"),
        "MemTotal:        65720320 kB\nMemAvailable:    22385000 kB\nSwapTotal:         4194304 kB\nSwapFree:          4194304 kB\n",
    )?;
    Ok(())
}

/// The report's line that starts with `start`, from the client's whole output; `None` when it is missing.
fn line_starting_with(output: &str, start: &str) -> Option<String> {
    output.lines().find(|line| line.starts_with(start)).map(str::to_owned)
}

#[tokio::test]
async fn the_service_line_shows_the_start_the_service_recorded() -> Result<(), TestError> {
    // Without the injected window the sample is its one second, so the two host requests are more
    // than a second apart: with the start read per request the two service lines differ. The procfs
    // root is the fixture's fake one; only the window stays the live default.
    let mut fixture = fixture()?;
    let procfs = fixture.procfs.to_string_lossy().into_owned();
    let mut service = start_service_with(&mut fixture, &[("AGENT_HOSTCTL_PROCFS", procfs)]).await?;
    let first = ask_long(&fixture.socket, &host_request(&fixture).await?).await?;
    let second = ask_long(&fixture.socket, &host_request(&fixture).await?).await?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;

    assert_eq!(first.outcome, HostOutcome::Done, "{}", first.text);
    let first_line =
        line_starting_with(&first.text, "agent-hostctl: this service, agent ").expect("a service line in the report");
    let second_line =
        line_starting_with(&second.text, "agent-hostctl: this service, agent ").expect("a service line in the report");
    assert_eq!(first_line, second_line);
    Ok(())
}

#[tokio::test]
async fn the_report_is_failed_when_no_section_is_readable() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let procfs = fixture.root.join("empty-procfs");
    std::fs::create_dir_all(&procfs)?;
    // The fake systemctl writes what it cannot name into its stderr: a path that must not reach the report.
    let bin = fixture.root.join("bin");
    std::fs::write(
        bin.join("systemctl"),
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\necho 'cannot open /home/pilot-secret' >&2\nexit 1\n",
            log = fixture.systemctl_log.to_string_lossy(),
        ),
    )?;
    std::fs::set_permissions(bin.join("systemctl"), std::fs::Permissions::from_mode(0o755))?;
    // A failing fake `podman` keeps the running tag unreadable: a real `podman` on the host with the
    // image tagged `main-<sha>` would otherwise make the live section readable and the report `Done`.
    write_program(&bin, "podman", "#!/bin/sh\nexit 1\n")?;

    // The statvfs target never exists, so the disk section fails through the real provider.
    let statvfs_target = fixture.root.join("statvfs-target-never-created");
    // The fixture feeds the service a test lock that is a directory and a `verify/` that is a file, so
    // neither the test lock nor the sizes section can be read and the test reads no real lock.
    let lock = fixture.root.join("lock-directory");
    std::fs::create_dir_all(&lock)?;
    std::fs::write(fixture.home.join("verify"), b"not a directory")?;
    let mut service = start_service_with(
        &mut fixture,
        &[
            ("AGENT_HOSTCTL_PROCFS", procfs.to_string_lossy().into_owned()),
            ("AGENT_HOSTCTL_SAMPLE_SECONDS", "0".to_owned()),
            (
                "AGENT_HOSTCTL_STATVFS_PATH",
                statvfs_target.to_string_lossy().into_owned(),
            ),
            ("TEST_LOCK_FILE", lock.to_string_lossy().into_owned()),
        ],
    )
    .await?;
    let reply = ask_long(&fixture.socket, &host_request(&fixture).await?).await?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;

    assert_eq!(reply.outcome, HostOutcome::Failed, "{}", reply.text);
    assert!(!reply.text.contains("/home"), "{}", reply.text);
    assert!(!reply.text.contains("cannot open"), "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "load: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "memory: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "disk: not readable").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn a_report_is_done_when_only_the_live_section_is_readable() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let procfs = fixture.root.join("empty-procfs");
    std::fs::create_dir_all(&procfs)?;
    // The fake systemctl fails, so no configured unit is readable and the services section is unreadable.
    let bin = fixture.root.join("bin");
    std::fs::write(
        bin.join("systemctl"),
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\necho 'cannot open /home/pilot-secret' >&2\nexit 1\n",
            log = fixture.systemctl_log.to_string_lossy(),
        ),
    )?;
    std::fs::set_permissions(bin.join("systemctl"), std::fs::Permissions::from_mode(0o755))?;
    // The live section is the one readable section: the fake podman names a `main-abc1234` tag and the
    // configuration names no origin.
    write_program(&bin, "podman", PODMAN_MAIN)?;
    // The test lock is a directory, which cannot be read as a file, so that section is unreadable too.
    let lock = fixture.root.join("lock-directory");
    std::fs::create_dir_all(&lock)?;
    // `verify/` is a file, not a directory, so the sizes walk fails and that section is unreadable too.
    std::fs::write(fixture.home.join("verify"), b"not a directory")?;
    // The statvfs target never exists, so the disk section fails through the real provider.
    let statvfs_target = fixture.root.join("statvfs-target-never-created");
    let service = start_service_with(
        &mut fixture,
        &[
            ("AGENT_HOSTCTL_PROCFS", procfs.to_string_lossy().into_owned()),
            ("AGENT_HOSTCTL_SAMPLE_SECONDS", "0".to_owned()),
            (
                "AGENT_HOSTCTL_STATVFS_PATH",
                statvfs_target.to_string_lossy().into_owned(),
            ),
            ("TEST_LOCK_FILE", lock.to_string_lossy().into_owned()),
        ],
    )
    .await?;
    let request = host_request(&fixture).await;
    let reply = match request {
        Ok(request) => ask_long(&fixture.socket, &request).await,
        Err(error) => Err(error),
    };
    let reply = stop_service(service, reply).await?;

    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live main-abc1234 · origin not set").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "load: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "test lock: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "sizes: not readable").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

/// Starts the fixture's service for a report whose original sections are all unreadable and answers one
/// host request: the fake `systemctl` fails, the procfs is empty and the statvfs target never exists, so
/// load, memory, cpu, disk and services are unreadable. `podman_body` and `git_body` are the fake `live`
/// programs, `origin` the configured origin, and `lock` the test lock file. The caller prepares whatever
/// makes the install sections readable; the test lock and the sizes are the caller's to feed too.
async fn partial_report_reply(
    fixture: &mut Fixture,
    origin: Option<&str>,
    podman_body: &str,
    git_body: &str,
    lock: &Path,
) -> Result<HostReply, TestError> {
    let procfs = fixture.root.join("empty-procfs");
    std::fs::create_dir_all(&procfs)?;
    let bin = fixture.root.join("bin");
    std::fs::write(
        bin.join("systemctl"),
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\necho 'cannot open /home/pilot-secret' >&2\nexit 1\n",
            log = fixture.systemctl_log.to_string_lossy(),
        ),
    )?;
    std::fs::set_permissions(bin.join("systemctl"), std::fs::Permissions::from_mode(0o755))?;
    write_program(&bin, "podman", podman_body)?;
    write_program(&bin, "git", git_body)?;
    let mut config = configuration(&fixture.root.join("service"), &fixture.home);
    if let Some(origin) = origin {
        config = format!("{config}origin = {origin:?}\n");
    }
    std::fs::write(fixture.root.join("hostctl.toml"), config)?;
    let statvfs_target = fixture.root.join("statvfs-target-never-created");
    let service = start_service_with(
        fixture,
        &[
            ("AGENT_HOSTCTL_PROCFS", procfs.to_string_lossy().into_owned()),
            ("AGENT_HOSTCTL_SAMPLE_SECONDS", "0".to_owned()),
            (
                "AGENT_HOSTCTL_STATVFS_PATH",
                statvfs_target.to_string_lossy().into_owned(),
            ),
            ("TEST_LOCK_FILE", lock.to_string_lossy().into_owned()),
        ],
    )
    .await?;
    let request = host_request(fixture).await;
    let reply = match request {
        Ok(request) => ask_long(&fixture.socket, &request).await,
        Err(error) => Err(error),
    };
    stop_service(service, reply).await
}

#[tokio::test]
async fn a_report_is_done_when_only_origin_main_is_readable() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    // The fake `podman` fails, so the running tag is unreadable; `git ls-remote` answers, so the origin
    // half is the one readable half of `live`.
    // The test lock is a directory and `verify/` is a file, so neither of those sections can be read.
    let lock = fixture.root.join("lock-directory");
    std::fs::create_dir_all(&lock)?;
    std::fs::write(fixture.home.join("verify"), b"not a directory")?;
    let reply = partial_report_reply(&mut fixture, Some(LIVE_ORIGIN), "#!/bin/sh\nexit 1\n", GIT_MAIN, &lock).await?;

    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live not readable (podman failed) · origin/main def5678").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "test lock: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "sizes: not readable").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn a_report_is_done_when_only_the_test_lock_is_readable() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    // The lock file does not exist, which the report reads as a free lock; `verify/` is a file, so the
    // sizes walk fails.
    let lock = fixture.root.join("no-test-lock");
    std::fs::write(fixture.home.join("verify"), b"not a directory")?;
    // No origin is configured and the fake `podman` fails, so both halves of `live` are unreadable.
    let reply = partial_report_reply(&mut fixture, None, "#!/bin/sh\nexit 1\n", GIT_MAIN, &lock).await?;

    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "test lock: free").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "sizes: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "live not readable").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn a_report_is_done_when_only_the_sizes_are_readable() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    // `verify/` does not exist, so the sizes walk reads it as an empty directory; the test lock is a
    // directory, so that section cannot be read.
    let lock = fixture.root.join("lock-directory");
    std::fs::create_dir_all(&lock)?;
    // No origin is configured and the fake `podman` fails, so both halves of `live` are unreadable.
    let reply = partial_report_reply(&mut fixture, None, "#!/bin/sh\nexit 1\n", GIT_MAIN, &lock).await?;

    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "sizes: verify 0.00 GiB").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "test lock: not readable").is_some(),
        "{}",
        reply.text
    );
    assert!(
        line_starting_with(&reply.text, "live not readable").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn the_client_prints_the_report_and_exits_zero_when_done() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let procfs = fixture.root.join("procfs");
    write_procfs(&procfs)?;
    let statvfs_target = fixture.root.join("statvfs-target");
    std::fs::create_dir_all(&statvfs_target)?;
    let mut service = start_service_with(
        &mut fixture,
        &[
            ("AGENT_HOSTCTL_PROCFS", procfs.to_string_lossy().into_owned()),
            ("AGENT_HOSTCTL_SAMPLE_SECONDS", "0".to_owned()),
            (
                "AGENT_HOSTCTL_STATVFS_PATH",
                statvfs_target.to_string_lossy().into_owned(),
            ),
        ],
    )
    .await?;
    let (code, report) = run_host_client(&fixture).await?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;

    assert_eq!(code, Some(0), "{report}");
    let cpus = u32::try_from(std::thread::available_parallelism()?.get())?;
    assert_eq!(
        line_starting_with(&report, "load: "),
        Some(format!("load: 1m 50.12 5m 74.50 15m 105.87 · cpus {cpus}")),
        "{report}"
    );
    let gib = 1024.0 * 1024.0 * 1024.0;
    assert_eq!(
        line_starting_with(&report, "memory: "),
        Some(format!(
            "memory: {:.2} of {:.2} GiB used, {:.2} GiB available · swap {:.2} of {:.2} GiB used",
            (65_720_320.0 - 22_385_000.0) * 1024.0 / gib,
            65_720_320.0 * 1024.0 / gib,
            22_385_000.0 * 1024.0 / gib,
            (4_194_304.0 - 4_194_304.0) * 1024.0 / gib,
            4_194_304.0 * 1024.0 / gib,
        )),
        "{report}"
    );
    let disk = line_starting_with(&report, "disk: ").expect("a disk line");
    assert!(disk.ends_with("on the filesystem of AGENTS_HOME"), "{report}");
    assert_eq!(
        line_starting_with(&report, "cpu: "),
        Some("cpu: not readable (the two reads of stat differ by no tick)".to_owned()),
        "{report}"
    );
    assert!(
        line_starting_with(&report, "services:").is_some()
            && report.contains("team-agents-daemon.service unknown since - ("),
        "{report}"
    );
    Ok(())
}

/// Writes an executable fake program `name` in `dir` with `body` as its text.
fn write_program(dir: &Path, name: &str, body: &str) -> Result<(), TestError> {
    let path = dir.join(name);
    std::fs::write(&path, body)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Starts the fixture's service with the fake procfs, a window of 0, a statvfs target, a free test
/// lock and the given origin, and the fake `podman` and `git` on `PATH`, then answers one host
/// request. Returns the reply.
async fn live_reply(
    fixture: &mut Fixture,
    origin: &str,
    podman_tags: &str,
    git_main: &str,
) -> Result<HostReply, TestError> {
    let config = format!(
        "{}origin = {:?}\n",
        configuration(&fixture.root.join("service"), &fixture.home),
        origin
    );
    std::fs::write(fixture.root.join("hostctl.toml"), config)?;
    write_program(
        &fixture.root.join("bin"),
        "podman",
        &format!("#!/bin/sh\necho '{podman_tags}'\n"),
    )?;
    write_program(
        &fixture.root.join("bin"),
        "git",
        &format!("#!/bin/sh\nprintf '{git_main}\\trefs/heads/main\\n'\n"),
    )?;
    let procfs = fixture.procfs.to_string_lossy().into_owned();
    let statvfs = fixture.root.join("statvfs-target");
    std::fs::create_dir_all(&statvfs)?;
    let lock = fixture.root.join("no-test-lock");
    let service = start_service_with(
        fixture,
        &[
            ("AGENT_HOSTCTL_PROCFS", procfs),
            ("AGENT_HOSTCTL_SAMPLE_SECONDS", "0".to_owned()),
            ("AGENT_HOSTCTL_STATVFS_PATH", statvfs.to_string_lossy().into_owned()),
            ("TEST_LOCK_FILE", lock.to_string_lossy().into_owned()),
        ],
    )
    .await?;
    let request = host_request(fixture).await;
    let reply = match request {
        Ok(request) => ask_long(&fixture.socket, &request).await,
        Err(error) => Err(error),
    };
    stop_service(service, reply).await
}

#[tokio::test]
async fn live_says_ahead_when_origin_main_differs() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply(
        &mut fixture,
        "https://example.com/you/team-agents.git",
        r#"["localhost/team-agents:latest","localhost/team-agents:main-abc1234"]"#,
        "def5678",
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live main-abc1234 · origin/main def5678 (ahead)").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn live_says_same_when_they_match() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply(
        &mut fixture,
        "https://example.com/you/team-agents.git",
        r#"["localhost/team-agents:latest","localhost/team-agents:main-abc1234"]"#,
        "abc1234",
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live main-abc1234 · origin/main abc1234 (same)").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

/// Runs `agent hostctl host --config` with no host credential: no `hostctl.token` in the `AGENTS_HOME` and no
/// `AGENT_SUPERVISOR_DIR`. Returns the exit code and the stderr.
async fn run_tokenless_host_client(fixture: &Fixture) -> Result<(Option<i32>, String), TestError> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .arg("host")
        .arg("--config")
        .arg(fixture.root.join("hostctl.toml"))
        .env_remove("AGENT_SUPERVISOR_DIR")
        .current_dir(&fixture.root)
        .kill_on_drop(true);
    let output = timeout(IO_TIMEOUT, command.output()).await??;
    Ok((output.status.code(), String::from_utf8(output.stderr)?))
}

/// A human with no host token and no supervisor directory fails with exit 1 and names what is missing.
#[tokio::test]
async fn the_client_without_a_host_credential_fails_naming_what_is_missing() -> Result<(), TestError> {
    let fixture = fixture()?;
    // No service runs, so the `AGENTS_HOME` holds no `hostctl.token`; no supervisor directory is named either.
    let (code, stderr) = run_tokenless_host_client(&fixture).await?;
    assert_eq!(code, Some(1));
    assert!(
        stderr.contains("no host credential") && stderr.contains("hostctl.token"),
        "{stderr}"
    );
    Ok(())
}

/// The origin the live failure path tests pin, an invented `example.com` URL.
const LIVE_ORIGIN: &str = "https://example.com/you/team-agents.git";

/// The fake `podman` that prints the `:latest` and `main-abc1234` tags.
const PODMAN_MAIN: &str =
    "#!/bin/sh\necho '[\"localhost/team-agents:latest\",\"localhost/team-agents:main-abc1234\"]'\n";

/// The fake `git` that prints `def5678` for `refs/heads/main`.
const GIT_MAIN: &str = "#!/bin/sh\nprintf 'def5678\\trefs/heads/main\\n'\n";

/// Starts the fixture's host service with `origin` (or none when it is `None`), the given fake `podman` and
/// `git` bodies, and answers one host request. The test lock is free, like `live_reply`.
async fn live_reply_with(
    fixture: &mut Fixture,
    origin: Option<&str>,
    podman_body: &str,
    git_body: &str,
) -> Result<HostReply, TestError> {
    let mut config = configuration(&fixture.root.join("service"), &fixture.home);
    if let Some(origin) = origin {
        config = format!("{config}origin = {origin:?}\n");
    }
    std::fs::write(fixture.root.join("hostctl.toml"), config)?;
    write_program(&fixture.root.join("bin"), "podman", podman_body)?;
    write_program(&fixture.root.join("bin"), "git", git_body)?;
    let procfs = fixture.procfs.to_string_lossy().into_owned();
    let statvfs = fixture.root.join("statvfs-target");
    std::fs::create_dir_all(&statvfs)?;
    let lock = fixture.root.join("no-test-lock");
    let service = start_service_with(
        fixture,
        &[
            ("AGENT_HOSTCTL_PROCFS", procfs),
            ("AGENT_HOSTCTL_SAMPLE_SECONDS", "0".to_owned()),
            ("AGENT_HOSTCTL_STATVFS_PATH", statvfs.to_string_lossy().into_owned()),
            ("TEST_LOCK_FILE", lock.to_string_lossy().into_owned()),
        ],
    )
    .await?;
    let request = host_request(fixture).await;
    let reply = match request {
        Ok(request) => ask_long(&fixture.socket, &request).await,
        Err(error) => Err(error),
    };
    stop_service(service, reply).await
}

#[tokio::test]
async fn live_says_not_readable_when_podman_fails() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply_with(&mut fixture, Some(LIVE_ORIGIN), "#!/bin/sh\nexit 1\n", GIT_MAIN).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live not readable (podman failed) · origin/main def5678").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn live_says_not_readable_when_podman_prints_no_json() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply_with(&mut fixture, Some(LIVE_ORIGIN), "#!/bin/sh\necho not-json\n", GIT_MAIN).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    let line = line_starting_with(
        &reply.text,
        "live not readable (podman image inspect printed no list of tags:",
    )
    .expect("the live line names the missing tag list");
    assert!(line.ends_with("· origin/main def5678"), "{line}");
    Ok(())
}

#[tokio::test]
async fn live_says_not_readable_when_the_image_has_no_main_tag() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply_with(
        &mut fixture,
        Some(LIVE_ORIGIN),
        "#!/bin/sh\necho '[\"localhost/team-agents:latest\"]'\n",
        GIT_MAIN,
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(
            &reply.text,
            "live not readable (the image localhost/team-agents:latest has no main-<sha> tag) · origin/main def5678"
        )
        .is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn live_says_not_readable_when_git_fails() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply_with(&mut fixture, Some(LIVE_ORIGIN), PODMAN_MAIN, "#!/bin/sh\nexit 1\n").await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live main-abc1234 · origin/main not readable (git failed)").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn live_says_not_readable_when_git_prints_no_main_ref() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply_with(
        &mut fixture,
        Some(LIVE_ORIGIN),
        PODMAN_MAIN,
        "#!/bin/sh\nprintf 'def5678\\trefs/heads/other\\n'\n",
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(
            &reply.text,
            "live main-abc1234 · origin/main not readable (git ls-remote printed no refs/heads/main)"
        )
        .is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

#[tokio::test]
async fn live_says_origin_not_set_without_an_origin() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    let reply = live_reply_with(&mut fixture, None, PODMAN_MAIN, GIT_MAIN).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
    assert!(
        line_starting_with(&reply.text, "live main-abc1234 · origin not set").is_some(),
        "{}",
        reply.text
    );
    Ok(())
}

/// Adds the pids the process sampling shows in the fixture's procfs: a cargo whose stat the mutator
/// keeps working on and whose command line names a task (and nothing else but a secret), a writer
/// whose io it keeps growing and whose working directory names the task, and one whose comm cannot
/// be read at all.
fn write_pid_dirs(procfs: &Path) -> Result<(), TestError> {
    let cargo = procfs.join("100");
    std::fs::create_dir_all(&cargo)?;
    std::fs::write(cargo.join("comm"), "cargo\n")?;
    std::fs::write(
        cargo.join("stat"),
        "100 (cargo) R 1 1 1 1 1 0 1 1 1 1 0 0 0 0 0 0 0 0 0\n",
    )?;
    std::fs::write(cargo.join("io"), "write_bytes: 0\n")?;
    std::fs::write(
        cargo.join("cmdline"),
        "/usr/bin/cargo\u{0}test\u{0}--x\u{0}/home/u/agents/tasks/task-20270101-010203-ab12/x\u{0}SECRET=1\u{0}",
    )?;
    let writer = procfs.join("200");
    std::fs::create_dir_all(&writer)?;
    std::fs::write(writer.join("comm"), "writer\n")?;
    std::fs::write(
        writer.join("stat"),
        "200 (writer) R 1 1 1 1 1 0 1 1 1 1 0 0 0 0 0 0 0 0 0\n",
    )?;
    std::fs::write(writer.join("io"), "write_bytes: 0\n")?;
    std::os::unix::fs::symlink("tasks/task-20270101-010203-ab12/work", writer.join("cwd"))?;
    let opaque = procfs.join("250");
    std::fs::create_dir_all(&opaque)?;
    std::fs::write(
        opaque.join("stat"),
        "250 (opaque) R 1 1 1 1 1 0 1 1 1 1 0 0 0 0 0 0 0 0 0\n",
    )?;
    std::fs::write(opaque.join("io"), "write_bytes: 0\n")?;
    Ok(())
}

/// A fake `getconf` for the query the top percentages count by: the ticks per second are the
/// fixture's own number, so no fact of the running machine enters the pinned parts.
fn write_fake_getconf(bin: &Path) -> Result<(), TestError> {
    let getconf = bin.join("getconf");
    std::fs::write(&getconf, "#!/bin/sh\necho 100\n")?;
    std::fs::set_permissions(&getconf, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Rewrites a fake procfs file atomically: the new content goes to a temporary name in the same
/// directory, which `rename` then moves over the old file whole. A reader that runs during the
/// rewrite then reads either the whole old or the whole new file, never an empty one.
fn rewrite_atomically(path: &Path, content: String) -> Result<(), std::io::Error> {
    let temporary = path.with_extension("next");
    std::fs::write(&temporary, content)?;
    std::fs::rename(&temporary, path)
}

/// A mutator in the background: each 250 ms it adds 25 ticks to the cargo's stat and 1.5 MB to the
/// writer's io, until `stop` is set. A one-second window always sees more than no step, so the two
/// top sections are filled whatever the request's exact phase in the 250 ms of the mutator. The
/// rewrites are atomic, so a reader of the service never sees a truncated file. The thread carries
/// the number of its failed rewrites in `failures` for the caller, which joins it and answers for
/// the rewrites; the fixture's fakes are its own files, so a rewrite only fails with the test's
/// directory gone.
fn start_mutator(procfs: PathBuf, stop: Arc<AtomicBool>, failures: Arc<AtomicUsize>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut ticks = 0u64;
        let mut bytes = 0u64;
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(250));
            ticks += 25;
            bytes += 1_500_000;
            let wrote_stat = rewrite_atomically(
                &procfs.join("100").join("stat"),
                format!("100 (cargo) R 1 1 1 1 1 0 1 1 1 1 {ticks} 0 0 0 0 0 0 0 0\n"),
            );
            let wrote_io = rewrite_atomically(&procfs.join("200").join("io"), format!("write_bytes: {bytes}\n"));
            if let Err(_lost) = wrote_stat {
                // A lost rewrite is a lost fixture write, not a lost assertion: the caller reads
                // the counter and fails the test on it, with the directory of the fixture gone.
                failures.fetch_add(1, Ordering::SeqCst);
                return;
            }
            if let Err(_lost) = wrote_io {
                failures.fetch_add(1, Ordering::SeqCst);
                return;
            }
        }
    })
}

/// The report of the service lists the top cpu writers and disk writers of the fake procfs with a
/// task from the command line or the working directory, counts the unreadable process, and keeps
/// nothing else of any command line or working directory. That the sections come from the fake whose
/// two readings are one second apart is the whole test's wait for real time.
#[tokio::test]
async fn the_report_lists_the_top_processes_taken_from_the_fake_procfs() -> Result<(), TestError> {
    let mut fixture = fixture()?;
    write_fake_getconf(&fixture.root.join("bin"))?;
    write_pid_dirs(&fixture.procfs)?;
    let stop = Arc::new(AtomicBool::new(false));
    let failures = Arc::new(AtomicUsize::new(0));
    let procfs = fixture.procfs.clone();
    let mutator = start_mutator(procfs.clone(), Arc::clone(&stop), Arc::clone(&failures));
    // The mutator is stopped and joined on every exit path: an early `?` after `start_service_with`
    // or `run_host_client` would drop the `JoinHandle` and leave the fixture-write failures unseen
    // (review finding 4). The body runs in one future and its outcome is answered after the cleanup.
    let outcome = async {
        let mut service = start_service_with(
            &mut fixture,
            &[
                ("AGENT_HOSTCTL_PROCFS", procfs.to_string_lossy().into_owned()),
                ("AGENT_HOSTCTL_SAMPLE_SECONDS", "1".to_owned()),
            ],
        )
        .await?;
        let (code, report) = run_host_client(&fixture).await?;
        service.start_kill()?;
        timeout(IO_TIMEOUT, service.wait()).await??;
        Ok::<_, TestError>((code, report))
    }
    .await;
    stop.store(true, Ordering::SeqCst);
    mutator.join().expect("the mutator thread ends and does not panic");
    assert_eq!(
        failures.load(Ordering::SeqCst),
        0,
        "the fixture's rewrites were written"
    );
    let (code, report) = outcome?;

    assert_eq!(code, Some(0), "{report}");
    let cpu = report.find("top cpu:");
    let writes = report.find("top disk writes:");
    let held = report.find("processes: 1 not readable").is_some();
    let (Some(cpu), Some(disk)) = (cpu, writes) else {
        panic!("there are the two top sections: {report}");
    };
    assert!(cpu < disk, "the cpu top comes before the disk top: {report}");
    assert!(held, "the unreadable process is counted: {report}");
    let cargo = report
        .lines()
        .find(|line| line.starts_with("cargo "))
        .expect("a cargo line in the top cpu section");
    assert!(cargo.ends_with("% cpu [task task-20270101-010203-ab12]"), "{cargo}");
    let disk_write_line = report
        .lines()
        .find(|line| line.starts_with("writer "))
        .expect("a writer line in the top disk writes section");
    assert!(
        disk_write_line.ends_with(" MB/s written [task task-20270101-010203-ab12]"),
        "{disk_write_line}"
    );
    assert!(!report.contains("/home/u"), "the report carries no home path: {report}");
    assert!(
        !report.contains("SECRET"),
        "the report carries no command line detail: {report}"
    );
    Ok(())
}

#[tokio::test]
async fn the_service_line_names_the_version_of_the_agent_binary() -> Result<(), TestError> {
    // #1362: the line said "agent <agent-core's version>"; the word `agent` must carry the version
    // of the agent crate, the one `agent --version` prints first.
    let mut fixture = fixture()?;
    let procfs = fixture.procfs.to_string_lossy().into_owned();
    let mut service = start_service_with(&mut fixture, &[("AGENT_HOSTCTL_PROCFS", procfs)]).await?;
    let answer = ask_long(&fixture.socket, &host_request(&fixture).await?).await?;
    service.start_kill()?;
    timeout(IO_TIMEOUT, service.wait()).await??;

    let line =
        line_starting_with(&answer.text, "agent-hostctl: this service, agent ").expect("a service line in the report");
    let expected = format!(
        "agent-hostctl: this service, agent {}, up since ",
        env!("CARGO_PKG_VERSION")
    );
    assert!(line.starts_with(&expected), "{line}");
    Ok(())
}
