//! `agent hostctl` host service audit transport regressions: the owner captures raw HostAction requests.
//!
//! The fixture starts a real hostctl service with full valid supervisor configuration, private invented alpha token
//! and owner control.token. A fake owner Unix listener at home/agent.sock captures raw owner HostAction requests and
//! returns an existing successful Response JSON. Bound all socket/process operations, kill_on_drop children and abort/join
//! listener tasks. Test supervisor status, notify, force restart refusal and rebuild refusal (no origin): each writes
//! canonical alpha host_action with exact verb/mode/outcome before host reply, never spoofed beta. Fake owner status
//! handling may return a refused status so actual host status fails; assert the captured audit outcome matches actual
//! host reply rather than incidental prose. Rotate owner control.token between calls and require fresh token on next audit.
//! When daemon socket absent, successful notify stays Done and stderr reports room audit failure with no credential leak.
//! Test host recovery token requests are not attributed to supervisor and wrong/missing supervisor credentials cause no
//! owner audit. Do not edit any existing tests/helpers/fakes.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::ids::SupervisorName;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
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

/// The minimal valid agents.toml with supervisors.alpha cli=claude and supervisors.beta cli=codex.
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

/// Starts `agent hostctl serve` with a configuration in `root` that names `agents_home`, and waits until its socket
/// accepts connections. The socket is in `root/service`, which the service makes itself. The child is killed when the
/// returned handle is dropped.
async fn start_service(root: &Path, agents_home: &Path) -> Result<(Child, PathBuf), TestError> {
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
        .spawn()?;
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// True once the service accepts a connection on `socket` and the socket's mode is 0600. The service creates the socket
/// file in `bind` and sets its mode afterwards, so a connection alone can precede the mode.
async fn serves_privately(socket: &Path) -> bool {
    UnixStream::connect(socket).await.is_ok()
        && std::fs::metadata(socket).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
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

/// Writes private supervisor token files with distinct invented values.
fn write_supervisor_tokens(agents_home: &Path, tokens: &BTreeMap<SupervisorName, String>) -> Result<(), TestError> {
    let supervisors_dir = agents_home.join("supervisors");
    if tokens.is_empty() {
        if supervisors_dir.exists() {
            std::fs::remove_dir_all(&supervisors_dir)?;
        }
        return Ok(());
    }
    std::fs::create_dir_all(&supervisors_dir)?;
    for (name, token) in tokens {
        let credential_dir = supervisors_dir.join(name.as_str());
        std::fs::create_dir_all(&credential_dir)?;
        let token_file = credential_dir.join("token");
        std::fs::write(&token_file, token)?;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Generates a distinct invented token value.
fn invent_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("token-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Asserts that a reply indicates authentication failure.
fn assert_auth_failed(reply: &HostReply) {
    assert_eq!(reply.outcome, HostOutcome::Failed);
}

/// Asserts that a reply indicates successful authentication.
fn assert_auth_succeeded(reply: &HostReply) {
    assert_eq!(reply.outcome, HostOutcome::Done);
}

/// Captures raw owner HostAction requests sent through the fake owner socket.
struct OwnerAuditCapture {
    /// The join handle of the fake owner server.
    server: JoinHandle<Result<(), TestError>>,
    /// The path to the fake owner socket.
    socket: PathBuf,
    /// The captured audit messages.
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
}

impl Drop for OwnerAuditCapture {
    fn drop(&mut self) {
        // Abort the fake owner server. We don't wait for it since this is a test fixture.
        self.server.abort();
    }
}

/// A captured host action request from the audit.
#[derive(Debug)]
struct CapturedRequest {
    /// The supervisor name from the request.
    supervisor: String,
    /// The verb from the request.
    verb: String,
    /// The mode from the request (if any).
    mode: Option<String>,
    /// The outcome from the request.
    outcome: String,
    /// The detail from the request (if any).
    detail: Option<String>,
}

/// Serves the fake owner socket that captures HostAction requests and responds with successful replies.
async fn serve_owner_audit(
    listener: UnixListener,
    _capture: Arc<Mutex<Vec<CapturedRequest>>>,
) -> Result<(), TestError> {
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
            let _response = parse_host_action_request(&line, &_capture).await?;
            let text = format!(
                "{}",
                json!({
                    "outcome": "done",
                    "text": "audit success"
                })
            );
            writer.write_all(text.as_bytes()).await?;
        }
    }
}

/// Parses a HostAction request and captures it for audit.
async fn parse_host_action_request(line: &str, capture: &Arc<Mutex<Vec<CapturedRequest>>>) -> Result<Value, TestError> {
    let request: Value =
        serde_json::from_str(line).map_err(|error| format!("the fake owner cannot read a request: {error}"))?;

    let command = request
        .get("command")
        .ok_or_else(|| "request missing command".to_string())?;
    let room = command.get("room").ok_or_else(|| "command missing room".to_string())?;
    let host_action = room
        .get("host_action")
        .ok_or_else(|| "room missing host_action".to_string())?;

    let supervisor = host_action.get("supervisor").and_then(|v| v.as_str()).unwrap_or("");
    let verb = host_action.get("verb").and_then(|v| v.as_str()).unwrap_or("");
    let mode = host_action.get("mode").and_then(|v| v.as_str()).map(|s| s.to_string());
    let outcome = host_action.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
    let detail = host_action
        .get("detail")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut captured = capture.lock().unwrap();
    captured.push(CapturedRequest {
        supervisor: supervisor.to_string(),
        verb: verb.to_string(),
        mode,
        outcome: outcome.to_string(),
        detail,
    });

    Ok(request)
}

/// Whether an I/O error says that the client left the connection: the connection ends, the daemon goes on serving.
fn client_is_gone(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

/// Runs `agent hostctl serve` with the configuration at `config` and a fake owner that captures audit requests.
async fn run_with_fake_owner(
    root: &Path,
    agents_home: &Path,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
) -> Result<(Child, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, agents_home))?;

    let listener = UnixListener::bind(agents_home.join("agent.sock"))?;
    let capture_clone = Arc::clone(&capture);
    let _server = tokio::spawn(serve_owner_audit(listener, capture_clone));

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

    Ok((child, socket))
}

/// Asserts that the captured request has the expected supervisor identity.
fn assert_supervisor_identity(captured: &[CapturedRequest], expected: &str) {
    assert_eq!(captured.len(), 1, "expected exactly one captured request");
    assert_eq!(captured[0].supervisor, expected, "supervisor identity mismatch");
}

/// Asserts that the captured request has the expected verb.
fn assert_verb(captured: &[CapturedRequest], expected: &str) {
    assert_eq!(captured.len(), 1, "expected exactly one captured request");
    assert_eq!(captured[0].verb, expected, "verb mismatch");
}

/// Asserts that the captured request has the expected mode.
fn assert_mode(captured: &[CapturedRequest], expected: Option<&str>) {
    assert_eq!(captured.len(), 1, "expected exactly one captured request");
    assert_eq!(captured[0].mode.as_deref(), expected, "mode mismatch");
}

/// Asserts that the captured request has the expected outcome.
fn assert_outcome(captured: &[CapturedRequest], expected: &str) {
    assert_eq!(captured.len(), 1, "expected exactly one captured request");
    assert_eq!(captured[0].outcome, expected, "outcome mismatch");
}

/// Asserts that no notification files were created.
fn assert_no_notification_files(service_dir: &Path) -> Result<(), TestError> {
    for entry in std::fs::read_dir(service_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("notification-") {
            return Err(
                std::io::Error::other(format!("unexpected notification file: {}", entry.path().display())).into(),
            );
        }
    }
    Ok(())
}

/// Asserts that no secret appears in the log.
fn assert_no_secret_in_log(log_content: &str) {
    assert!(!log_content.contains("token-"), "secret found in log: {log_content}");
}

#[tokio::test]
async fn hostctl_audit_captures_status_request_as_alpha_host_action() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    let alpha_token = invent_token();
    let beta_token = invent_token();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    tokens.insert("beta".parse()?, beta_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a status request as beta but authenticated with alpha token
    let status_request = format!(r#"{{"verb":"status","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &status_request).await?;
    assert_auth_succeeded(&reply);

    // Verify the captured audit shows alpha identity, not spoofed beta
    let captured = capture.lock().unwrap();
    assert_supervisor_identity(&*captured, "alpha");
    assert_verb(&*captured, "status");
    assert_outcome(&*captured, "done");

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_captures_notify_request_as_alpha_host_action() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    let alpha_token = invent_token();
    let beta_token = invent_token();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    tokens.insert("beta".parse()?, beta_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a notify request as beta but authenticated with alpha token
    let notify_request =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_succeeded(&reply);

    // Verify the captured audit shows alpha identity, not spoofed beta
    let captured = capture.lock().unwrap();
    assert_supervisor_identity(&*captured, "alpha");
    assert_verb(&*captured, "notify");
    assert_outcome(&*captured, "done");

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_refuses_force_restart_when_allow_force_is_false() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    let alpha_token = invent_token();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a restart request with force mode - should be refused
    let restart_request = format!(r#"{{"verb":"restart","mode":"force","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &restart_request).await?;
    assert_eq!(reply.outcome, HostOutcome::Refused, "force restart should be refused");

    // Verify the captured audit shows the refusal
    let captured = capture.lock().unwrap();
    assert_supervisor_identity(&*captured, "alpha");
    assert_verb(&*captured, "restart");
    assert_eq!(captured[0].mode.as_deref(), Some("force"));
    assert_eq!(captured[0].outcome, "refused");

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_refuses_rebuild_when_no_origin_configured() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors but no build/image/origin
    std::fs::write(
        home.join("agents.toml"),
        r#"[control]
require_token = true

[sandbox]
mode = "full"

[supervisors.alpha]
cli = "claude"
"#,
    )?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    let alpha_token = invent_token();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a rebuild request - should be refused due to no origin configured
    let rebuild_request = format!(r#"{{"verb":"rebuild","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &rebuild_request).await?;
    assert_eq!(
        reply.outcome,
        HostOutcome::Refused,
        "rebuild should be refused without origin"
    );

    // Verify the captured audit shows the refusal
    let captured = capture.lock().unwrap();
    assert_supervisor_identity(&*captured, "alpha");
    assert_verb(&*captured, "rebuild");
    assert_eq!(captured[0].outcome, "refused");

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_rotates_control_token_between_calls() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    let old_token = invent_token();
    let new_token = invent_token();
    tokens.insert("alpha".parse()?, old_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // First call with old token
    let first_request = format!(r#"{{"verb":"status","from":"beta","token":"{old_token}"}}"#);
    let reply1 = ask(&socket, &first_request).await?;
    assert_auth_succeeded(&reply1);

    // Verify the captured audit shows alpha identity
    let captured1 = capture.lock().unwrap();
    assert_supervisor_identity(&*captured1, "alpha");

    // Rotate the token on disk
    tokens.clear();
    tokens.insert("alpha".parse()?, new_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    // Second call with new token
    let second_request = format!(r#"{{"verb":"status","from":"beta","token":"{new_token}"}}"#);
    let reply2 = ask(&socket, &second_request).await?;
    assert_auth_succeeded(&reply2);

    // Verify the captured audit still shows alpha identity
    let captured2 = capture.lock().unwrap();
    assert_supervisor_identity(&*captured2, "alpha");

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_old_token_after_rotation_fails() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write initial supervisor tokens
    let old_token = invent_token();
    let new_token = invent_token();
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, old_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Request with old token should succeed initially
    let request_old = format!(r#"{{"verb":"status","from":"beta","token":"{old_token}"}}"#);
    let reply_old = ask(&socket, &request_old).await?;
    assert_auth_succeeded(&reply_old);

    // Rotate the token on disk
    tokens.clear();
    tokens.insert("alpha".parse()?, new_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    // Old token should now be rejected
    let reply_new = ask(&socket, &request_old).await?;
    assert_eq!(
        reply_new.outcome,
        HostOutcome::Failed,
        "old token should be rejected after rotation"
    );

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_wrong_supervisor_credentials_cause_no_owner_audit() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens - only alpha has a valid token
    let mut tokens = BTreeMap::new();
    let alpha_token = invent_token();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a request with wrong supervisor credentials (wrong token for beta)
    let wrong_token = invent_token();
    let wrong_request = format!(r#"{{"verb":"status","from":"beta","token":"{wrong_token}"}}"#);
    let reply = ask(&socket, &wrong_request).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "wrong credentials should fail");

    // Verify no owner audit was captured for failed authentication
    let captured = capture.lock().unwrap();
    assert_eq!(captured.len(), 0, "failed authentication should not create owner audit");

    Ok(())
}

#[tokio::test]
async fn hostctl_audit_missing_supervisor_credentials_cause_no_owner_audit() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Do NOT write any supervisor tokens

    let capture = Arc::new(Mutex::new(Vec::new()));
    let capture_clone = Arc::clone(&capture);

    let (_service, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a request without any token
    let no_token_request = r#"{"verb":"status","from":"beta"}"#;
    let reply = ask(&socket, &no_token_request).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "missing credentials should fail");

    // Verify no owner audit was captured for failed authentication
    let captured = capture.lock().unwrap();
    assert_eq!(captured.len(), 0, "failed authentication should not create owner audit");

    Ok(())
}
