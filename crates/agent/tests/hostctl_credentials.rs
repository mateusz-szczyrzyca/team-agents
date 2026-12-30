//! `agent hostctl` authentication process regressions: the service authenticates supervisors by their tokens.
//!
//! The service reads `AGENTS_HOME/supervisors/<name>/token` and derives identity from a separate `token` credential,
//! never caller `from`. A legacy request without a token is refused when any supervisor is
//! configured. A request with a token of its own supervisor succeeds, and its log line names that supervisor. A request
//! with another token fails, and its log line does not leak the token.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use agent_core::ids::SupervisorName;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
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
    timeout(IO_TIMEOUT, async {
        while !host_token_ready(agents_home) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok((child, socket))
}

/// True once the service has created its persistent private recovery token in `agents_home`.
fn host_token_ready(agents_home: &Path) -> bool {
    std::fs::metadata(agents_home.join("hostctl.token")).is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o600)
}

/// True once the service accepts a connection on `socket` and the socket's mode is 0600. The service creates the socket
/// file in `bind` and sets its mode afterwards, so a connection alone can precede the mode.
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

/// Asserts that no notification files are left behind.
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
    // The log should not contain the actual token values
    // We check that it doesn't contain our invented tokens
    assert!(!log_content.contains("token-"), "secret found in log: {log_content}");
}

#[tokio::test]
async fn missing_token_with_omitted_from_refuses_all_verbs() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, invent_token());
    tokens.insert("beta".parse()?, invent_token());
    write_supervisor_tokens(&home, &tokens)?;

    let (_service, socket) = start_service(&root, &home).await?;

    // Test all verbs with omitted "from"
    let status_request = r#"{"verb":"status"}"#;
    let notify_request = r#"{"verb":"notify","title":"test","text":"test"}"#;
    let restart_request = r#"{"verb":"restart","mode":"force"}"#;
    let rebuild_request = r#"{"verb":"rebuild"}"#;

    for (verb, request) in &[
        ("status", status_request),
        ("notify", notify_request),
        ("restart", restart_request),
        ("rebuild", rebuild_request),
    ] {
        let reply = ask(&socket, request).await?;
        assert_auth_failed(&reply);
        assert_eq!(reply.outcome, HostOutcome::Failed, "verb {verb}");
    }

    // Check that no notification files were created
    assert_no_notification_files(&root.join("service"))?;

    // Check that the log doesn't contain secrets
    let log_content = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    assert_no_secret_in_log(&log_content);

    Ok(())
}

#[tokio::test]
async fn missing_token_with_spoofed_from_refuses_all_verbs() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, invent_token());
    tokens.insert("beta".parse()?, invent_token());
    write_supervisor_tokens(&home, &tokens)?;

    let (_service, socket) = start_service(&root, &home).await?;

    // Test all verbs with spoofed "from"
    let status_request = r#"{"verb":"status","from":"spoofed"}"#;
    let notify_request = r#"{"verb":"notify","title":"test","text":"test","from":"spoofed"}"#;
    let restart_request = r#"{"verb":"restart","mode":"force","from":"spoofed"}"#;
    let rebuild_request = r#"{"verb":"rebuild","from":"spoofed"}"#;

    for (verb, request) in &[
        ("status", status_request),
        ("notify", notify_request),
        ("restart", restart_request),
        ("rebuild", rebuild_request),
    ] {
        let reply = ask(&socket, request).await?;
        assert_auth_failed(&reply);
        assert_eq!(reply.outcome, HostOutcome::Failed, "verb {verb}");
    }

    // Check that no notification files were created
    assert_no_notification_files(&root.join("service"))?;

    // Check that the log doesn't contain secrets
    let log_content = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    assert_no_secret_in_log(&log_content);

    Ok(())
}

#[tokio::test]
async fn invalid_token_refuses_requests() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, invent_token());
    tokens.insert("beta".parse()?, invent_token());
    write_supervisor_tokens(&home, &tokens)?;

    let (_service, socket) = start_service(&root, &home).await?;

    // Test all verbs with invalid token
    let status_request = r#"{"verb":"status","from":"beta","token":"invalid-token"}"#;
    let notify_request = r#"{"verb":"notify","title":"test","text":"test","from":"beta","token":"invalid-token"}"#;
    let restart_request = r#"{"verb":"restart","mode":"force","from":"beta","token":"invalid-token"}"#;
    let rebuild_request = r#"{"verb":"rebuild","from":"beta","token":"invalid-token"}"#;

    for (verb, request) in &[
        ("status", status_request),
        ("notify", notify_request),
        ("restart", restart_request),
        ("rebuild", rebuild_request),
    ] {
        let reply = ask(&socket, request).await?;
        assert_auth_failed(&reply);
        assert_eq!(reply.outcome, HostOutcome::Failed, "verb {verb}");
    }

    // Check that no notification files were created
    assert_no_notification_files(&root.join("service"))?;

    // Check that the log doesn't contain secrets
    let log_content = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    assert_no_secret_in_log(&log_content);

    Ok(())
}

#[tokio::test]
async fn valid_alpha_token_permits_notify_and_log_names_alpha() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write minimal agents.toml with supervisors
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;

    // Write supervisor tokens
    let alpha_token = invent_token();
    let beta_token = invent_token();
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    tokens.insert("beta".parse()?, beta_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let (_service, socket) = start_service(&root, &home).await?;

    // Test notify with valid alpha token
    let notify_request =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_succeeded(&reply);

    // Check that the log names alpha rather than spoofed beta
    let log_content = std::fs::read_to_string(root.join("service").join("hostctl.log"))?;
    assert!(
        log_content.contains(r#"from="alpha""#),
        "log should name alpha supervisor: {log_content}"
    );
    assert!(
        !log_content.contains("beta"),
        "log should not mention beta supervisor: {log_content}"
    );
    assert_no_secret_in_log(&log_content);

    Ok(())
}

#[tokio::test]
async fn rotating_alpha_disk_token_rejects_old_and_permits_new() -> Result<(), TestError> {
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

    let (_service, socket) = start_service(&root, &home).await?;

    // Request with old token should succeed
    let notify_request_old =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{old_token}"}}"#);
    let reply = ask(&socket, &notify_request_old).await?;
    assert_auth_succeeded(&reply);

    // Rotate the token on disk
    tokens.clear();
    tokens.insert("alpha".parse()?, new_token.clone());
    write_supervisor_tokens(&home, &tokens)?;

    // Old token should now be rejected
    let reply = ask(&socket, &notify_request_old).await?;
    assert_auth_failed(&reply);

    // New token should be accepted
    let notify_request_new =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{new_token}"}}"#);
    let reply = ask(&socket, &notify_request_new).await?;
    assert_auth_succeeded(&reply);

    Ok(())
}

#[tokio::test]
async fn malformed_agents_toml_and_unreadable_malformed_token_files_fail_closed() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write malformed agents.toml
    std::fs::write(home.join("agents.toml"), "malformed-toml-content")?;

    let (_service, socket) = start_service(&root, &home).await?;

    // Request should be refused due to malformed config
    let notify_request = r#"{"verb":"notify","title":"test","text":"test","from":"beta","token":"any-token"}"#;
    let reply = ask(&socket, notify_request).await?;
    // Should fail closed - authentication should not work with malformed config
    assert_eq!(reply.outcome, HostOutcome::Failed);

    // Now create proper agents.toml but with unreadable token file
    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let supervisors_dir = home.join("supervisors");
    std::fs::create_dir_all(&supervisors_dir)?;
    let alpha_dir = supervisors_dir.join("alpha");
    std::fs::create_dir_all(&alpha_dir)?;
    let token_file = alpha_dir.join("token");
    std::fs::write(&token_file, "valid-token")?;
    // Make token file unreadable
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o000))?;

    let reply = ask(
        &socket,
        r#"{"verb":"notify","title":"test","text":"test","from":"beta","token":"valid-token"}"#,
    )
    .await?;
    // Should fail closed - authentication should not work with unreadable token
    assert_eq!(reply.outcome, HostOutcome::Failed);
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600))?;
    std::fs::write(&token_file, "\u{fffd}\ninvalid\n")?;
    let reply = ask(
        &socket,
        r#"{"verb":"notify","title":"test","text":"test","from":"beta","token":"valid-token"}"#,
    )
    .await?;
    assert_eq!(reply.outcome, HostOutcome::Failed);

    Ok(())
}

#[tokio::test]
async fn hostctl_token_exists_with_mode0600_after_binding_persists_when_service_stops() -> Result<(), TestError> {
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

    let (mut service, _socket) = start_service(&root, &home).await?;

    let token_file = home.join("hostctl.token");
    let host_token = std::fs::read_to_string(&token_file)?;
    let metadata = std::fs::metadata(&token_file)?;
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

    // Stop the service
    service.kill().await?;

    // Token file should still exist
    assert!(token_file.exists(), "token file should persist after service stops");

    // Start a new service - should authenticate correctly
    let (_service2, socket) = start_service(&root, &home).await?;

    // Test that authentication still works
    let notify_request = format!(
        r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{}"}}"#,
        host_token.trim()
    );
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_succeeded(&reply);

    Ok(())
}

#[tokio::test]
async fn second_service_failing_to_bind_cannot_replace_token() -> Result<(), TestError> {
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

    // Start first service
    let (service1, socket) = start_service(&root, &home).await?;

    let token_before = std::fs::read(home.join("hostctl.token"))?;
    let config2 = root.join("hostctl.toml");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent"));
    cmd.arg("hostctl")
        .arg("serve")
        .arg("--config")
        .arg(&config2)
        .current_dir(&root)
        .kill_on_drop(true)
        .stderr(Stdio::piped());

    let output = timeout(IO_TIMEOUT, cmd.output()).await??;
    assert!(!output.status.success());
    assert_eq!(std::fs::read(home.join("hostctl.token"))?, token_before);

    // First service should still work
    let notify_request =
        format!(r#"{{"verb":"notify","title":"test","text":"test","from":"beta","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_succeeded(&reply);

    // Ensure first service is still running
    drop(service1);

    Ok(())
}

#[tokio::test]
async fn supervisors_directory_without_configured_supervisors_refuses_tokenless_request() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    std::fs::write(home.join("agents.toml"), r#"language = "English""#)?;
    std::fs::create_dir(home.join("supervisors"))?;

    let (_service, socket) = start_service(&root, &home).await?;

    let notify_request = r#"{"verb":"notify","title":"test","text":"test"}"#;
    let reply = ask(&socket, notify_request).await?;
    assert_auth_failed(&reply);
    assert_no_notification_files(&root.join("service"))?;

    Ok(())
}

#[tokio::test]
async fn shared_supervisor_token_is_refused() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let shared = invent_token();
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, shared.clone());
    tokens.insert("beta".parse()?, shared.clone());
    write_supervisor_tokens(&home, &tokens)?;

    let (_service, socket) = start_service(&root, &home).await?;

    let notify_request = format!(r#"{{"verb":"notify","title":"test","text":"test","token":"{shared}"}}"#);
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_failed(&reply);
    assert_no_notification_files(&root.join("service"))?;

    Ok(())
}

#[tokio::test]
async fn supervisor_token_with_mode_0644_is_refused() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let alpha_token = invent_token();
    let beta_token = invent_token();
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, alpha_token.clone());
    tokens.insert("beta".parse()?, beta_token);
    write_supervisor_tokens(&home, &tokens)?;
    let alpha_token_file = home.join("supervisors").join("alpha").join("token");
    std::fs::set_permissions(&alpha_token_file, std::fs::Permissions::from_mode(0o644))?;

    let (_service, socket) = start_service(&root, &home).await?;

    let notify_request = format!(r#"{{"verb":"notify","title":"test","text":"test","token":"{alpha_token}"}}"#);
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_failed(&reply);
    assert_no_notification_files(&root.join("service"))?;

    Ok(())
}

#[tokio::test]
async fn host_recovery_token_with_mode_0644_is_refused() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    std::fs::write(home.join("agents.toml"), minimal_agents_toml())?;
    let mut tokens = BTreeMap::new();
    tokens.insert("alpha".parse()?, invent_token());
    tokens.insert("beta".parse()?, invent_token());
    write_supervisor_tokens(&home, &tokens)?;

    let (_service, socket) = start_service(&root, &home).await?;
    let host_token_file = home.join("hostctl.token");
    let host_token = std::fs::read_to_string(&host_token_file)?;
    std::fs::set_permissions(&host_token_file, std::fs::Permissions::from_mode(0o644))?;

    let notify_request = format!(
        r#"{{"verb":"notify","title":"test","text":"test","token":"{}"}}"#,
        host_token.trim()
    );
    let reply = ask(&socket, &notify_request).await?;
    assert_auth_failed(&reply);
    assert_no_notification_files(&root.join("service"))?;

    Ok(())
}

#[tokio::test]
async fn legacy_tokenless_notify_succeeds_without_supervisor_configuration() -> Result<(), TestError> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;

    // Write agents.toml WITHOUT supervisors
    std::fs::write(home.join("agents.toml"), r#"language = "English""#)?;

    // Ensure no supervisor tokens exist
    let supervisors_dir = home.join("supervisors");
    if supervisors_dir.exists() {
        std::fs::remove_dir_all(&supervisors_dir)?;
    }

    let (_service, socket) = start_service(&root, &home).await?;

    // Legacy request without "from" should succeed when no supervisors configured
    let notify_request = r#"{"verb":"notify","title":"test","text":"test"}"#;
    let reply = ask(&socket, notify_request).await?;
    // Should succeed because no supervisors are configured
    assert_eq!(reply.outcome, HostOutcome::Done);

    Ok(())
}
