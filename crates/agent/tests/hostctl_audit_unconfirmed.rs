//! The host service's room audit against a busy owner that reads a host action but acknowledges it too late.
//!
//! A busy daemon still retains a host action it has read (live 31.12.2026: one status audit timed out after 10 s,
//! the daemon wrote it 40 s later, and the next identical status wrote it a second time). A real
//! `agent hostctl serve` process runs against a fake owner at `AGENTS_HOME/agent.sock` that counts every host action
//! it reads and leaves the first one unanswered: the repeated identical status must not write it again.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::protocol::{Command as DaemonCommand, Frame, Reply, Request, Response, RoomRequest};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::time::timeout;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture; longer than the service's own
/// 10-second audit deadline, which the first request waits out.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Private credential of the fixture's `pilot` supervisor.
const PILOT_TOKEN: &str = "pilot-invented-token";

/// The configuration of the fixture, with the service socket in `dir` and the `AGENTS_HOME`.
fn configuration(dir: &Path, agents_home: &Path) -> String {
    format!(
        "socket = {socket:?}\nagents_home = {home:?}\nunits = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\nbuild = [\"true\"]\nnotify = [\"true\"]\nwait_minutes = 240\n\
         restarts_per_hour = 4\nallow_force = false\n",
        socket = dir.join("hostctl.sock").to_string_lossy().into_owned(),
        home = agents_home.to_string_lossy().into_owned(),
    )
}

/// Writes a private fixture credential.
fn write_token(path: &Path, token: &str) -> Result<(), TestError> {
    std::fs::write(path, token)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Answers one connection like a busy daemon: status and restart checks normally; every host action read is counted
/// in `entries`, the first one is left unanswered past the service's deadline, later ones get `Applied`.
async fn serve_connection(stream: UnixStream, entries: Arc<Mutex<usize>>) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
        let (request, format) = Request::from_line_negotiated(&line)?;
        let reply = match request.command {
            DaemonCommand::Status(_) => Reply::Teams { teams: vec![] },
            DaemonCommand::RestartCheck => Reply::RestartCheck { blockers: vec![] },
            DaemonCommand::Room(RoomRequest::HostAction { .. }) => {
                let first = {
                    let mut count = entries.lock().map_err(|error| error.to_string())?;
                    *count += 1;
                    *count == 1
                };
                if first {
                    // Busy: the action is read and retained, the acknowledgement never comes in time.
                    std::future::pending::<()>().await;
                }
                Reply::Applied {
                    tasks: vec![],
                    entry: None,
                }
            }
            other => return Err(format!("unexpected owner command: {other:?}").into()),
        };
        let line = Frame::Response(Response::ok(request.id, reply)).to_line_for(format)?;
        writer.write_all(line.as_bytes()).await?;
    }
    Ok(())
}

/// Sends one request line and reads its reply, waiting until the service closes the connection after its audit.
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
        Ok::<HostReply, TestError>(serde_json::from_str(&reply)?)
    })
    .await?
}

#[tokio::test]
async fn a_status_audit_read_but_acknowledged_too_late_is_not_written_again() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(
        home.join("agents.toml"),
        "[control]\nrequire_token = true\n\n[sandbox]\nmode = \"full\"\n\n[supervisors.pilot]\ncli = \"claude\"\n",
    )?;
    std::fs::create_dir_all(home.join("supervisors/pilot"))?;
    write_token(&home.join("supervisors/pilot/token"), PILOT_TOKEN)?;
    write_token(&home.join("control.token"), "owner-invented-initial")?;

    let entries = Arc::new(Mutex::new(0_usize));
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let counted = Arc::clone(&entries);
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => return Err::<(), TestError>(error.into()),
            };
            tokio::spawn(serve_connection(stream, Arc::clone(&counted)));
        }
    });

    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, &home))?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(["hostctl", "serve", "--config"])
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    timeout(IO_TIMEOUT, async {
        while UnixStream::connect(&socket).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;

    let request = format!(r#"{{"verb":"status","from":"pilot","token":"{PILOT_TOKEN}"}}"#);
    // The service closes the first connection only once its audit has given up on the busy owner.
    let first = ask_until_closed(&socket, &request).await?;
    let second = ask_until_closed(&socket, &request).await?;
    assert_eq!(first.outcome, HostOutcome::Done, "{}", first.text);
    assert_eq!(second, first);
    assert_eq!(*entries.lock().map_err(|error| error.to_string())?, 1);

    server.abort();
    child.start_kill()?;
    let output = timeout(IO_TIMEOUT, child.wait_with_output()).await??;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log = std::fs::read_to_string(service.join("hostctl.log")).unwrap_or_default();
    assert!(
        stderr.contains("room audit failed") || log.contains("room audit failed"),
        "the late acknowledgement is still logged: {stderr}\n{log}"
    );
    Ok(())
}
