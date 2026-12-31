//! `agent hostctl` host service audit transport regressions: the owner captures raw `HostAction` requests.
//!
//! The fixture starts a real hostctl service with full valid supervisor configuration, private invented alpha token
//! and owner control.token. A fake owner Unix listener at home/agent.sock captures raw owner `HostAction` requests and
//! returns an existing successful `Response` JSON. Bound all socket/process operations, `kill_on_drop` children and abort/join
//! listener tasks. Test supervisor status, notify, force restart refusal and rebuild refusal (no origin): each writes
//! canonical alpha `host_action` with exact verb/mode/outcome before host reply, never spoofed beta. Fake owner status
//! handling may return a refused status so actual host status fails; assert the captured audit outcome matches actual
//! host reply rather than incidental prose. Rotate owner control.token between calls and require fresh token on next audit.
//! When daemon socket absent, successful notify stays Done and stderr reports room audit failure with no credential leak.
//! Test host recovery token requests are not attributed to supervisor and wrong/missing supervisor credentials cause no
//! owner audit. Do not edit any existing tests/helpers/fakes.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Command as DaemonCommand, Frame, Reply, Request, Response, RoomRequest, Versions};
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

/// The short bound for a reply that must not wait for the room audit's ten-second deadline.
const REPLY_BEFORE_AUDIT_TIMEOUT: Duration = Duration::from_secs(2);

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

/// Asserts that a reply indicates successful authentication.
fn assert_auth_succeeded(reply: &HostReply) {
    assert_eq!(reply.outcome, HostOutcome::Done, "{}", reply.text);
}

/// Owns the service and its fake daemon until explicit bounded cleanup.
struct OwnerAuditCapture {
    /// Real temporary host service, killed on drop after a failed assertion.
    child: Child,
    /// Fake daemon listener, aborted on drop and explicitly joined on success.
    server: JoinHandle<Result<(), TestError>>,
}

impl OwnerAuditCapture {
    /// Stops both fixture tasks and observes their termination.
    ///
    /// The fake daemon is stopped before the service is killed (#1304): a service killed while an answer of the fake
    /// daemon is still unread in its socket resets that connection, and the fake daemon's next read would report the
    /// reset as the test's failure. An error the fake daemon met during the test has ended its task already, and is
    /// still returned.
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

impl Drop for OwnerAuditCapture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// One authenticated owner request, captured before its successful response.
#[derive(Debug, Clone)]
struct CapturedRequest {
    /// Credential supplied to the owner listener.
    token: String,
    /// Canonical supervisor, independent of caller-supplied from text.
    supervisor: String,
    /// Host verb.
    verb: String,
    /// Restart mode, absent for other verbs.
    mode: Option<String>,
    /// Actual host operation outcome.
    outcome: String,
}

/// Writes a private fixture credential.
fn write_token(path: &Path, token: &str) -> Result<(), TestError> {
    std::fs::write(path, token)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Answers real daemon protocol lines, retaining only owner `HostAction` requests. When `status_versions` is set,
/// status answers carry invented daemon versions; it is off for every test that does not opt in.
async fn serve_owner_audit(
    listener: UnixListener,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    status_versions: Option<Arc<AtomicBool>>,
) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = timeout(IO_TIMEOUT, lines.next_line()).await?? {
            let (request, format) = Request::from_line_negotiated(&line)?;
            let is_status = matches!(&request.command, DaemonCommand::Status(_));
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
                                agent_core::hostctl::RestartMode::Wait => "wait".to_owned(),
                                agent_core::hostctl::RestartMode::Force => "force".to_owned(),
                            }),
                            outcome: match outcome {
                                HostOutcome::Done => "done",
                                HostOutcome::Refused => "refused",
                                HostOutcome::Failed => "failed",
                            }
                            .to_owned(),
                        });
                    Reply::Room {
                        entries: vec![],
                        more: false,
                    }
                }
                other => return Err(format!("unexpected fake-owner command: {other:?}").into()),
            };
            let mut response = Response::ok(request.id, reply);
            if is_status
                && status_versions
                    .as_ref()
                    .is_some_and(|enabled| enabled.load(Ordering::SeqCst))
            {
                response.daemon_versions = Some(Versions {
                    agent: "test-agent".to_owned(),
                    agent_core: "test-core".to_owned(),
                    agent_runtime: "test-runtime".to_owned(),
                    agent_web: "test-web".to_owned(),
                });
            }
            let line = Frame::Response(response).to_line_for(format)?;
            writer.write_all(line.as_bytes()).await?;
        }
    }
}

/// Starts the temporary service with an owner token and a joined fake daemon.
async fn run_with_fake_owner(
    root: &Path,
    agents_home: &Path,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
) -> Result<(OwnerAuditCapture, PathBuf), TestError> {
    run_with_fake_owner_status_versions(root, agents_home, capture, None).await
}

/// Starts the temporary service with an owner token and a joined fake daemon whose status answers can opt in to
/// carrying invented versions.
async fn run_with_fake_owner_status_versions(
    root: &Path,
    agents_home: &Path,
    capture: Arc<Mutex<Vec<CapturedRequest>>>,
    status_versions: Option<Arc<AtomicBool>>,
) -> Result<(OwnerAuditCapture, PathBuf), TestError> {
    let service = root.join("service");
    let socket = service.join("hostctl.sock");
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&service, agents_home))?;
    write_token(&agents_home.join("control.token"), "owner-invented-initial")?;
    // Every configured supervisor needs its private credential, even when a test uses only alpha.
    let beta_dir = agents_home.join("supervisors/beta");
    if !beta_dir.join("token").exists() {
        std::fs::create_dir_all(&beta_dir)?;
        write_token(&beta_dir.join("token"), "beta-invented-unused")?;
    }
    let listener = UnixListener::bind(agents_home.join("agent.sock"))?;
    let server = tokio::spawn(serve_owner_audit(listener, capture, status_versions));
    let child = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config)
        .current_dir(root)
        .kill_on_drop(true)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let fixture = OwnerAuditCapture { child, server };
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((fixture, socket))
}

/// Waits until the fake owner has captured `expected` requests, bounded by [`IO_TIMEOUT`].
async fn wait_for_captured(capture: &Mutex<Vec<CapturedRequest>>, expected: usize) -> Result<(), TestError> {
    timeout(IO_TIMEOUT, async {
        loop {
            let count = capture.lock().map_err(|error| error.to_string())?.len();
            if count >= expected {
                return Ok::<(), TestError>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

/// Asserts that the captured request has the expected supervisor identity.
fn assert_supervisor_identity(captured: &[CapturedRequest], expected: &str) {
    let [entry] = captured else {
        assert_eq!(captured.len(), 1, "expected exactly one captured request");
        return;
    };
    assert_eq!(entry.supervisor, expected, "supervisor identity mismatch");
}

/// Asserts that the captured request has the expected verb.
fn assert_verb(captured: &[CapturedRequest], expected: &str) {
    let [entry] = captured else {
        assert_eq!(captured.len(), 1, "expected exactly one captured request");
        return;
    };
    assert_eq!(entry.verb, expected, "verb mismatch");
}

/// Asserts that the captured request has the expected outcome.
fn assert_outcome(captured: &[CapturedRequest], expected: &str) {
    let [entry] = captured else {
        assert_eq!(captured.len(), 1, "expected exactly one captured request");
        return;
    };
    assert_eq!(entry.outcome, expected, "outcome mismatch");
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a status request as beta but authenticated with alpha token
    let status_request = format!(r#"{{"verb":"status","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &status_request).await?;
    assert_auth_succeeded(&reply);

    // Verify the captured audit shows alpha identity, not spoofed beta
    wait_for_captured(&capture, 1).await?;
    {
        let captured = capture.lock().unwrap();
        assert_supervisor_identity(&captured, "alpha");
        assert_verb(&captured, "status");
        assert_outcome(&captured, "done");
    }
    fixture.shutdown().await?;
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a notify request as beta but authenticated with alpha token
    let notify_request =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_succeeded(&reply);

    // Verify the captured audit shows alpha identity, not spoofed beta
    wait_for_captured(&capture, 1).await?;
    {
        let captured = capture.lock().unwrap();
        assert_supervisor_identity(&captured, "alpha");
        assert_verb(&captured, "notify");
        assert_outcome(&captured, "done");
    }
    fixture.shutdown().await?;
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a restart request with force mode - should be refused
    let restart_request = format!(r#"{{"verb":"restart","mode":"force","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &restart_request).await?;
    assert_eq!(
        reply.outcome,
        HostOutcome::Failed,
        "force restart should be refused: {}",
        reply.text
    );

    // Verify the captured audit shows the refusal
    wait_for_captured(&capture, 1).await?;
    {
        let captured = capture.lock().unwrap();
        assert_supervisor_identity(&captured, "alpha");
        assert_verb(&captured, "restart");
        assert_eq!(captured[0].mode.as_deref(), Some("force"));
        assert_eq!(captured[0].outcome, "failed");
    }
    fixture.shutdown().await?;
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a rebuild request - should be refused due to no origin configured
    let rebuild_request = format!(r#"{{"verb":"rebuild","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &rebuild_request).await?;
    assert_eq!(
        reply.outcome,
        HostOutcome::Refused,
        "rebuild should be refused without origin"
    );

    // Verify the captured audit shows the refusal
    wait_for_captured(&capture, 1).await?;
    {
        let captured = capture.lock().unwrap();
        assert_supervisor_identity(&captured, "alpha");
        assert_verb(&captured, "rebuild");
        assert_eq!(captured[0].outcome, "refused");
    }
    fixture.shutdown().await?;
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
    let status_versions = Arc::new(AtomicBool::new(false));

    let (fixture, socket) =
        run_with_fake_owner_status_versions(&root, &home, capture_clone, Some(Arc::clone(&status_versions))).await?;

    let request = format!(r#"{{"verb":"status","from":"beta","token":"{old_token}"}}"#);
    let reply1 = ask(&socket, &request).await?;
    assert_auth_succeeded(&reply1);
    wait_for_captured(&capture, 1).await?;
    {
        let first = capture.lock().unwrap();
        assert_supervisor_identity(&first, "alpha");
        assert_eq!(first[0].token, "owner-invented-initial");
    }
    status_versions.store(true, Ordering::SeqCst);
    write_token(&home.join("control.token"), &new_token)?;
    let reply2 = ask(&socket, &request).await?;
    assert_auth_succeeded(&reply2);
    wait_for_captured(&capture, 2).await?;
    {
        let both = capture.lock().unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].supervisor, "alpha");
        assert_eq!(both[1].supervisor, "alpha");
        assert_eq!(both[0].token, "owner-invented-initial");
        assert_eq!(both[1].token, new_token);
    }

    fixture.shutdown().await?;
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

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

    wait_for_captured(&capture, 1).await?;
    {
        let retained = capture.lock().unwrap();
        assert_supervisor_identity(&retained, "alpha");
        assert_eq!(retained[0].verb, "status");
        assert_eq!(retained[0].outcome, "done");
    }
    fixture.shutdown().await?;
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a request with wrong supervisor credentials (wrong token for beta)
    let wrong_token = invent_token();
    let wrong_request = format!(r#"{{"verb":"status","from":"beta","token":"{wrong_token}"}}"#);
    let reply = ask(&socket, &wrong_request).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "wrong credentials should fail");

    // Verify no owner audit was captured for failed authentication
    {
        let captured = capture.lock().unwrap();
        assert_eq!(captured.len(), 0, "failed authentication should not create owner audit");
    }
    fixture.shutdown().await?;
    Ok(())
}

/// The answer of a supervisor host action is written before the room audit waits on a hung daemon.
#[tokio::test]
async fn hostctl_reply_is_written_before_a_hung_owner_audit_completes() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    let alpha_token = invent_token();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    tokens.insert("beta".parse()?, invent_token());
    write_supervisor_tokens(&home, &tokens)?;
    write_token(&home.join("control.token"), "owner-invented-hung")?;
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let server = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await?;
        std::future::pending::<Result<(), TestError>>().await
    });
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
    let fixture = OwnerAuditCapture { child, server };
    timeout(IO_TIMEOUT, async {
        while !serves_privately(&socket).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let notify_request =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{alpha_token}"}}"#);
    let reply = timeout(REPLY_BEFORE_AUDIT_TIMEOUT, ask(&socket, &notify_request)).await??;
    assert_auth_succeeded(&reply);
    fixture.shutdown().await?;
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

    let (fixture, socket) = run_with_fake_owner(&root, &home, capture_clone).await?;

    // Send a request without any token
    let no_token_request = r#"{"verb":"status","from":"beta"}"#;
    let reply = ask(&socket, no_token_request).await?;
    assert_eq!(reply.outcome, HostOutcome::Failed, "missing credentials should fail");

    // Verify no owner audit was captured for failed authentication
    {
        let captured = capture.lock().unwrap();
        assert_eq!(captured.len(), 0, "failed authentication should not create owner audit");
    }
    fixture.shutdown().await?;
    Ok(())
}
