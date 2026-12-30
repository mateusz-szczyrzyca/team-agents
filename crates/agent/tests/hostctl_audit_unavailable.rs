//! Hostctl audit regressions for an unavailable room and for host recovery credentials: a successful host
//! operation must survive an audit failure, the failure is logged without credentials, and the host recovery token
//! never creates a supervisor action.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Command as DaemonCommand, Frame, Reply, Request, Response, RoomRequest};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::time::timeout;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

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

/// The minimal valid `agents.toml` with `supervisors.alpha` and `supervisors.beta`.
fn minimal_agents_toml() -> String {
    r#"[control]
require_token = true

[sandbox]
mode = "full"

[supervisors.alpha]
cli = "claude"

[supervisors.beta]
cli = "codex"
"#
    .to_owned()
}

/// Writes a private credential file with mode 0600.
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
    // The mode first: a probe connection opens only once the service is listening privately, so the probes do not
    // fill the service's connection slots before the test's own request (#1304).
    std::fs::metadata(socket).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
        && UnixStream::connect(socket).await.is_ok()
}

/// Sends one request line to the service's socket and reads its one reply line.
async fn ask(socket: &Path, line: &str) -> Result<HostReply, TestError> {
    timeout(IO_TIMEOUT, async {
        let stream = UnixStream::connect(socket).await?;
        let (reader, mut writer) = stream.into_split();
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut reply = String::new();
        BufReader::new(reader).read_line(&mut reply).await?;
        Ok::<HostReply, TestError>(serde_json::from_str(&reply)?)
    })
    .await?
}

/// A real temporary hostctl service with piped stderr, killed on drop after a failed assertion.
struct RunningService {
    /// The hostctl service process.
    child: Child,
    /// The service socket, ready for requests.
    socket: PathBuf,
}

impl RunningService {
    /// Stops the service and returns everything it wrote to stderr.
    async fn stop_and_stderr(mut self) -> Result<String, TestError> {
        self.child.start_kill()?;
        timeout(IO_TIMEOUT, self.child.wait()).await??;
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            timeout(IO_TIMEOUT, pipe.read_to_string(&mut stderr)).await??;
        }
        Ok(stderr)
    }

    /// Waits until stderr contains `marker`, then stops the service and returns all stderr text.
    async fn stop_after_stderr_contains(mut self, marker: &str) -> Result<String, TestError> {
        let mut stderr = String::new();
        let pipe = self
            .child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("the service has no stderr pipe"))?;
        let mut reader = BufReader::new(pipe);
        timeout(IO_TIMEOUT, async {
            let mut line = String::new();
            loop {
                line.clear();
                let read = reader.read_line(&mut line).await?;
                if read == 0 {
                    return Err("the service closed stderr before the expected log line".into());
                }
                stderr.push_str(&line);
                if stderr.contains(marker) {
                    return Ok::<(), TestError>(());
                }
            }
        })
        .await??;
        self.child.start_kill()?;
        timeout(IO_TIMEOUT, self.child.wait()).await??;
        timeout(IO_TIMEOUT, reader.read_to_string(&mut stderr)).await??;
        Ok(stderr)
    }
}

/// Starts a real hostctl service with the fixture configuration, supervisor tokens and owner token.
async fn start_service(root: &Path, agents_home: &Path) -> Result<RunningService, TestError> {
    std::fs::write(agents_home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, "alpha-invented-token".to_owned());
    tokens.insert("beta".parse()?, "beta-invented-token".to_owned());
    write_supervisor_tokens(agents_home, &tokens)?;
    write_token(&agents_home.join("control.token"), "owner-invented-token")?;
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, agents_home))?;
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    timeout(IO_TIMEOUT, async {
        while !host_token_ready(agents_home) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(RunningService { child, socket })
}

/// True once the service has created its persistent private recovery token in `agents_home`.
fn host_token_ready(agents_home: &Path) -> bool {
    std::fs::metadata(agents_home.join("hostctl.token")).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
}

/// Serves one fake owner listener, capturing raw `HostAction` request lines and answering successful room replies.
async fn serve_owner(
    listener: UnixListener,
    captured: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut line = String::new();
        if BufReader::new(reader).read_line(&mut line).await? == 0 {
            continue;
        }
        captured.lock().map_err(|error| error.to_string())?.push(line.clone());
        let (request, format) = Request::from_line_negotiated(&line)?;
        let reply = match request.command {
            DaemonCommand::Room(RoomRequest::HostAction { .. }) => Reply::Room {
                entries: vec![],
                more: false,
            },
            _ => Reply::Teams { teams: vec![] },
        };
        let line = Frame::Response(Response::ok(request.id, reply)).to_line_for(format)?;
        writer.write_all(line.as_bytes()).await?;
    }
}

/// A successful supervisor notification stays done when the daemon socket is absent, and the failed room audit is
/// logged to stderr without leaking any credential.
#[tokio::test]
async fn an_unavailable_room_is_logged_without_changing_the_notify_outcome_or_leaking_credentials()
-> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let service = start_service(&root, &home).await?;

    let request = r#"{"verb":"notify","title":"test","text":"test","from":"beta","token":"alpha-invented-token"}"#;
    let reply = ask(&service.socket, request).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);

    let stderr = service.stop_after_stderr_contains("hostctl room audit failed").await?;
    assert!(
        stderr.contains("hostctl room audit failed"),
        "the audit failure was not logged: {stderr}"
    );
    for secret in [
        "alpha-invented-token",
        "beta-invented-token",
        "owner-invented-token",
        "hostctl_",
    ] {
        assert!(
            !stderr.contains(secret),
            "the audit failure log leaked a credential: {stderr}"
        );
    }
    Ok(())
}

/// A request authenticated by the persistent host recovery token is not attributed to a supervisor and creates no
/// owner `HostAction` request.
#[tokio::test]
async fn host_recovery_authentication_creates_no_supervisor_audit() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let server = tokio::spawn(serve_owner(listener, std::sync::Arc::clone(&captured)));
    let service = start_service(&root, &home).await?;
    let host_token = std::fs::read_to_string(home.join("hostctl.token"))?;

    let request = format!(
        r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{}"}}"#,
        host_token.trim()
    );
    let reply = ask(&service.socket, &request).await?;
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);

    {
        let captured = captured.lock().map_err(|error| error.to_string())?;
        assert_eq!(
            captured.len(),
            0,
            "host recovery was audited as a supervisor: {captured:?}"
        );
    }
    service.stop_and_stderr().await?;
    server.abort();
    match timeout(IO_TIMEOUT, server).await? {
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error.into()),
        Ok(result) => result,
    }
}
