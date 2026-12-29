//! The credential transport of the `agent hostctl` client as processes: every verb carries a private credential in its
//! raw request, read from the supervisor's directory named by `AGENT_SUPERVISOR_DIR` or, without that environment, from
//! the home's private `hostctl.token`. A missing credential fails the invocation before it connects and never falls
//! back to the other credential. The service is a fake listener on a local socket that captures the raw JSON lines and
//! answers one typed reply; no host service, daemon, container or real agent CLI runs.

use std::error::Error;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command as ClientCommand;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn Error + Send + Sync>;

/// Maximum duration of one external process or bounded socket exchange in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum duration of the whole exchange of one connection at the fake service.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);

/// The environment variable that names a supervisor's private credential directory.
const SUPERVISOR_VARIABLE: &str = "AGENT_SUPERVISOR_DIR";

/// The file of a supervisor's private credential inside its directory.
const SUPERVISOR_TOKEN_FILE: &str = "token";

/// The persistent host credential of the home, private to the owner.
const HOST_TOKEN_FILE: &str = "hostctl.token";

/// The invocation of the notify verb, the one the tests of a single captured request line use.
const NOTIFY_ARGS: [&str; 5] = ["notify", "--title", "notify title", "--text", "notify text"];

/// The invocations of the four client verbs: the verb the request names, and the command line after `agent hostctl`.
const VERBS: [(&str, &[&str]); 4] = [
    ("status", &["status"]),
    ("notify", NOTIFY_ARGS.as_slice()),
    ("restart", &["restart", "--force"]),
    ("rebuild", &["rebuild"]),
];

/// The configuration the fixture writes: a valid `hostctl.toml` naming the fake socket and the home, with the units,
/// the image, the build and notify commands, the wait, the hourly restarts and a forced restart it allows.
fn configuration(socket: &Path, agents_home: &Path) -> Result<String, TestError> {
    Ok(format!(
        "socket = {}\n\
         agents_home = {}\n\
         units = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\n\
         build = [\"true\"]\n\
         notify = [\"true\"]\n\
         wait_minutes = 240\n\
         restarts_per_hour = 1\n\
         allow_force = true\n",
        toml_string(socket)?,
        toml_string(agents_home)?,
    ))
}

/// The quoted TOML basic string of `path`: the fixture paths are canonicalised temporary paths, so they hold no
/// quote and no backslash that a TOML basic string would have to escape.
fn toml_string(path: &Path) -> Result<String, TestError> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::other(format!("the path {} is not UTF-8", path.display())))?;
    Ok(format!("\"{text}\""))
}

/// One isolated fixture: a private root with the configuration, the home, the socket of the fake service and a
/// supervisor's private credential directory.
struct Fixture {
    /// The temporary root, kept until the test ends so the fixture stays on disk.
    _root: TempDir,
    /// The configuration file the client commands read with `--config`.
    config: PathBuf,
    /// The home the configuration names, where the persistent host credential lives.
    home: PathBuf,
    /// The path the fake service listens on, as the configuration names it.
    socket: PathBuf,
    /// A supervisor's private credential directory, as `AGENT_SUPERVISOR_DIR` names one.
    supervisor: PathBuf,
}

impl Fixture {
    /// Makes an isolated fixture: the root, its home and supervisor directory, and the configuration naming the fake
    /// socket and the home.
    fn make() -> Result<Fixture, TestError> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let home = root.join("home");
        std::fs::create_dir(&home)?;
        let supervisor = root.join("supervisor");
        std::fs::create_dir(&supervisor)?;
        std::fs::set_permissions(&supervisor, std::fs::Permissions::from_mode(0o700))?;
        let socket = root.join("hostctl.sock");
        let config = root.join("hostctl.toml");
        std::fs::write(&config, configuration(&socket, &home)?)?;
        Ok(Fixture {
            _root: dir,
            config,
            home,
            socket,
            supervisor,
        })
    }

    /// Binds the fake service on the fixture's socket: it answers at most `limit` connections with one typed reply and
    /// captures each raw request line. Its socket is private to the owner, as the service makes one.
    fn start_fake(&self, limit: usize) -> Result<FakeService, TestError> {
        let listener = UnixListener::bind(&self.socket)?;
        std::fs::set_permissions(&self.socket, std::fs::Permissions::from_mode(0o600))?;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn(serve_requests(listener, limit, Arc::clone(&captured)));
        Ok(FakeService { captured, task })
    }

    /// Writes the private credential file of the fixture's supervisor and returns the invented value.
    fn write_supervisor_credential(&self) -> Result<String, TestError> {
        let credential = invent_token();
        write_private_file(&self.supervisor.join(SUPERVISOR_TOKEN_FILE), &credential)?;
        Ok(credential)
    }

    /// Writes the private persistent host credential of the fixture's home and returns the invented value.
    fn write_host_credential(&self) -> Result<String, TestError> {
        let credential = invent_host_credential();
        write_private_file(&self.home.join(HOST_TOKEN_FILE), &credential)?;
        Ok(credential)
    }
}

/// The fake service of a test: a listener that answers a bounded number of connections with one typed done reply and
/// captures every raw request line. The accepting task is aborted when the test no longer needs the service.
struct FakeService {
    /// The captured raw request lines, in the order their connections arrived.
    captured: Arc<Mutex<Vec<String>>>,
    /// The accepting task.
    task: JoinHandle<()>,
}

impl FakeService {
    /// The captured raw request lines so far.
    fn captured(&self) -> Vec<String> {
        capture_of(&self.captured).clone()
    }

    /// Aborts the accepting task; the captured requests remain until the service is dropped.
    fn stop(self) {
        self.task.abort();
    }
}

/// Locks the capture of `captured`, recovering the data of a poisoned lock: the only mutation is one push that
/// cannot panic, so the vector stays consistent.
fn capture_of(captured: &Mutex<Vec<String>>) -> MutexGuard<'_, Vec<String>> {
    captured.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Accepts at most `limit` connections on `listener`, answering each with one bounded exchange.
async fn serve_requests(listener: UnixListener, limit: usize, captured: Arc<Mutex<Vec<String>>>) {
    for _ in 0..limit {
        let Ok((stream, _peer)) = listener.accept().await else {
            return;
        };
        let Ok(Ok(())) = timeout(EXCHANGE_TIMEOUT, serve_exchange(stream, &captured)).await else {
            return;
        };
    }
}

/// Captures the one raw request line of `stream` and answers it with the typed done reply.
async fn serve_exchange(stream: UnixStream, captured: &Mutex<Vec<String>>) -> Result<(), TestError> {
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    BufReader::new(reader).read_line(&mut line).await?;
    capture_of(captured).push(line);
    let reply = HostReply {
        outcome: HostOutcome::Done,
        text: "ok".to_owned(),
    };
    let reply_line = format!("{}\n", serde_json::to_string(&reply)?);
    writer.write_all(reply_line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

/// Writes `contents` to `path` and makes it private to the owner, as a credential file must be.
fn write_private_file(path: &Path, contents: &str) -> Result<(), TestError> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other(format!("the credential file {} has no parent", path.display())))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(path, contents)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// The next invented supervisor credential value.
fn invent_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let value = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("token-{value}")
}

/// The next invented persistent host credential, in the shape the service generates.
fn invent_host_credential() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let generation = NEXT.fetch_add(1, Ordering::Relaxed);
    let body = format!("{generation:032x}");
    format!("hostctl_{body}{body}")
}

/// Runs one `agent hostctl` invocation: `args` after the verb, `--config` naming the fixture's configuration, and
/// without the supervisor environment unless `supervisor` names a credential directory. Returns the process output.
async fn run_client(args: &[&str], config: &Path, supervisor: Option<&Path>) -> Result<Output, TestError> {
    let mut command = ClientCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .args(args)
        .arg("--config")
        .arg(config)
        .env_remove(SUPERVISOR_VARIABLE)
        .kill_on_drop(true);
    if let Some(directory) = supervisor {
        command.env(SUPERVISOR_VARIABLE, directory);
    }
    Ok(timeout(IO_TIMEOUT, command.output()).await??)
}

/// Runs one client invocation and returns its exit code and both output streams as text.
async fn run_client_text(
    args: &[&str],
    config: &Path,
    supervisor: Option<&Path>,
) -> Result<(Option<i32>, String, String), TestError> {
    let Output { status, stdout, stderr } = run_client(args, config, supervisor).await?;
    Ok((status.code(), String::from_utf8(stdout)?, String::from_utf8(stderr)?))
}

/// Asserts that neither output stream of an invocation prints any part of `credential`.
fn assert_credential_not_printed(stdout: &str, stderr: &str, credential: &str) {
    assert!(
        !stdout.contains(credential) && !stderr.contains(credential),
        "the credential was printed: {stdout} {stderr}"
    );
}

/// Parses one captured raw request line into its JSON value.
fn parse_request(line: &str) -> Result<serde_json::Value, TestError> {
    Ok(serde_json::from_str(line)?)
}

/// Asserts that the raw request names `verb` and carries exactly `credential` as its credential.
fn assert_request_carries(request: &serde_json::Value, verb: &str, credential: &str) {
    assert_eq!(
        request.get("verb").and_then(serde_json::Value::as_str),
        Some(verb),
        "the request names the asked verb: {request}"
    );
    assert_eq!(
        request.get("token").and_then(serde_json::Value::as_str),
        Some(credential),
        "the request carries the current credential: {request}"
    );
}

/// Every verb of the client carries the current credential of the supervisor's directory named by its environment, and
/// prints none of it. The status verb reaches the host socket although no daemon runs in the home.
#[tokio::test]
async fn every_verb_carries_its_environment_supervisor_token_without_printing_it() -> Result<(), TestError> {
    let fixture = Fixture::make()?;
    let credential = fixture.write_supervisor_credential()?;
    let service = fixture.start_fake(VERBS.len())?;

    for (asked, (verb, args)) in VERBS.into_iter().enumerate() {
        let (code, stdout, stderr) = run_client_text(args, &fixture.config, Some(&fixture.supervisor)).await?;
        assert_eq!(code, Some(0), "{verb} exits with the done reply: {stdout} {stderr}");
        assert_eq!(stdout, "ok\n", "{verb} prints the reply text: {stderr}");
        assert_credential_not_printed(&stdout, &stderr, credential.as_str());
        let requests = service.captured();
        assert_eq!(requests.len(), asked + 1, "{verb} made exactly one request: {stderr}");
        let request = parse_request(&requests[asked])?;
        assert_request_carries(&request, verb, credential.as_str());
    }
    service.stop();
    Ok(())
}

/// The next invocation reads the credential file again: a rotated credential is carried and the previous one is not.
#[tokio::test]
async fn the_next_invocation_reads_the_rotated_supervisor_token() -> Result<(), TestError> {
    let fixture = Fixture::make()?;
    let first = fixture.write_supervisor_credential()?;
    let service = fixture.start_fake(2)?;

    let (code, stdout, stderr) =
        run_client_text(NOTIFY_ARGS.as_slice(), &fixture.config, Some(&fixture.supervisor)).await?;
    assert_eq!(
        code,
        Some(0),
        "the first invocation exits with the done reply: {stdout} {stderr}"
    );
    let requests = service.captured();
    assert_eq!(requests.len(), 1, "the first invocation made one request: {stderr}");
    let first_request = parse_request(&requests[0])?;
    assert_request_carries(&first_request, "notify", first.as_str());

    let second = fixture.write_supervisor_credential()?;
    let (code, stdout, stderr) =
        run_client_text(NOTIFY_ARGS.as_slice(), &fixture.config, Some(&fixture.supervisor)).await?;
    assert_eq!(
        code,
        Some(0),
        "the second invocation exits with the done reply: {stdout} {stderr}"
    );
    let requests = service.captured();
    assert_eq!(requests.len(), 2, "the second invocation made one request: {stderr}");
    let second_request = parse_request(&requests[1])?;
    assert_request_carries(&second_request, "notify", second.as_str());
    service.stop();
    Ok(())
}

/// Without the supervisor environment the client carries the home's persistent host credential and prints none of it.
#[tokio::test]
async fn the_host_client_without_supervisor_environment_carries_the_home_credential() -> Result<(), TestError> {
    let fixture = Fixture::make()?;
    let credential = fixture.write_host_credential()?;
    let service = fixture.start_fake(1)?;

    let (code, stdout, stderr) = run_client_text(NOTIFY_ARGS.as_slice(), &fixture.config, None).await?;
    assert_eq!(
        code,
        Some(0),
        "the invocation exits with the done reply: {stdout} {stderr}"
    );
    assert_eq!(stdout, "ok\n", "the invocation prints the reply text: {stderr}");
    assert_credential_not_printed(&stdout, &stderr, "hostctl_");
    assert_credential_not_printed(&stdout, &stderr, credential.as_str());
    let requests = service.captured();
    assert_eq!(requests.len(), 1, "the invocation made one request: {stderr}");
    let request = parse_request(&requests[0])?;
    assert_request_carries(&request, "notify", credential.as_str());
    service.stop();
    Ok(())
}

/// A human status invocation asks the daemon directly, with or without a persistent host credential, and never
/// depends on the hostctl service being up.
#[tokio::test]
async fn human_status_asks_the_daemon_directly_even_when_a_host_credential_exists() -> Result<(), TestError> {
    let fixture = Fixture::make()?;
    let daemon_socket = fixture.home.join("agent.sock");
    let expected = format!("daemon does not answer at {}", daemon_socket.display());

    let (code, stdout, stderr) = run_client_text(&["status"], &fixture.config, None).await?;
    assert_eq!(code, Some(1), "status without a credential exits 1: {stdout} {stderr}");
    assert!(
        stdout.contains(&expected),
        "status uses the daemon path: {stdout} {stderr}"
    );

    fixture.write_host_credential()?;
    let (code, stdout, stderr) = run_client_text(&["status"], &fixture.config, None).await?;
    assert_eq!(
        code,
        Some(1),
        "status with a host credential exits 1: {stdout} {stderr}"
    );
    assert!(
        stdout.contains(&expected),
        "human status still uses the daemon path: {stdout} {stderr}"
    );
    assert!(
        !stdout.contains("cannot reach the hostctl service") && !stderr.contains("cannot reach the hostctl service"),
        "human status must not contact the hostctl service: {stdout} {stderr}"
    );
    Ok(())
}

/// A missing environment credential fails the invocation before it connects; the home's credential is never used as a
/// fallback and never printed.
#[tokio::test]
async fn a_missing_environment_credential_fails_before_connecting() -> Result<(), TestError> {
    let fixture = Fixture::make()?;
    let home_credential = fixture.write_host_credential()?;
    let service = fixture.start_fake(1)?;

    let (code, stdout, stderr) =
        run_client_text(NOTIFY_ARGS.as_slice(), &fixture.config, Some(&fixture.supervisor)).await?;
    assert_ne!(
        code,
        Some(0),
        "the invocation fails without its credential: {stdout} {stderr}"
    );
    assert_credential_not_printed(&stdout, &stderr, "hostctl_");
    assert_credential_not_printed(&stdout, &stderr, home_credential.as_str());
    let requests = service.captured();
    assert_eq!(
        requests.len(),
        0,
        "the invocation connected without its credential: {requests:?}"
    );
    service.stop();
    Ok(())
}
