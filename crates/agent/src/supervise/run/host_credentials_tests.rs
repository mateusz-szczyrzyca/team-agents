//! The credential transport of the supervisor's host client: every request carries the private credential of the
//! supervisor's directory, read again for each request, and a missing credential refuses the request before it
//! connects. The host service is a fake listener on a local socket that captures the raw JSON lines and answers one
//! typed reply; no host service, daemon, container or real agent CLI runs.

use super::*;
use agent_core::hostctl::{HostOutcome, HostReply};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// The errors of the isolated fixture of a test.
type TestError = Box<dyn std::error::Error + Send + Sync>;

/// How long one exchange with the fake host service may take.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one request of the host client may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a test observes that the fake host service is not reached at all.
const OBSERVE_TIMEOUT: Duration = Duration::from_millis(200);

/// The file of a supervisor's private credential inside its directory.
const TOKEN_FILE: &str = "token";

/// The invented credential the fixture writes first.
const FIRST_CREDENTIAL: &str = "alpha-credential-one";

/// The invented credential the fixture writes when the credential is rotated.
const SECOND_CREDENTIAL: &str = "alpha-credential-two";

/// One isolated fixture: a temporary private supervisor directory with its credential file, and the path of the socket
/// the fake host service listens on.
struct Fixture {
    /// The temporary root, kept until the test ends so the fixture stays on disk.
    _root: TempDir,
    /// The supervisor's private directory, where its credential file lives.
    directory: PathBuf,
    /// The path the fake host service listens on.
    socket: PathBuf,
}

impl Fixture {
    /// Makes an isolated fixture: a temporary root, the supervisor's private directory and the path of the fake socket.
    fn make() -> Result<Fixture, TestError> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let directory = root.join("supervisor");
        std::fs::create_dir(&directory)?;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        Ok(Fixture {
            _root: dir,
            directory,
            socket: root.join("hostctl.sock"),
        })
    }

    /// Writes the private credential file of the supervisor with `value`.
    fn write_credential(&self, value: &str) -> Result<(), TestError> {
        let path = self.directory.join(TOKEN_FILE);
        std::fs::write(&path, value)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    /// Binds the fake host service on the fixture's socket: it answers at most `limit` connections with one typed reply
    /// and captures every raw request line.
    fn start_fake(&self, limit: usize) -> Result<FakeService, TestError> {
        let listener = UnixListener::bind(&self.socket)?;
        std::fs::set_permissions(&self.socket, std::fs::Permissions::from_mode(0o600))?;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let accepted = Arc::new(AtomicUsize::new(0));
        let reached = Arc::new(Notify::new());
        let task = tokio::spawn(serve_requests(
            listener,
            limit,
            Arc::clone(&captured),
            Arc::clone(&accepted),
            Arc::clone(&reached),
        ));
        Ok(FakeService {
            captured,
            accepted,
            reached,
            task: Some(task),
        })
    }

    /// The host client under test: the supervisor `alpha` with the fixture's private credential directory.
    fn client(&self) -> HostClient {
        HostClient::new(self.socket.clone(), 240, "alpha".to_owned()).credential_directory(self.directory.clone())
    }
}

/// The fake host service of a test: it answers a bounded number of connections with one typed reply, captures every
/// raw request line and counts the connections it accepted.
struct FakeService {
    /// The captured raw request lines, in the order their connections arrived.
    captured: Arc<Mutex<Vec<String>>>,
    /// The number of connections the service accepted.
    accepted: Arc<AtomicUsize>,
    /// The signal of every accepted connection, so that a test can observe that none arrived.
    reached: Arc<Notify>,
    /// The accepting task.
    task: Option<JoinHandle<Result<(), TestError>>>,
}

impl FakeService {
    /// The captured raw request lines so far.
    fn captured(&self) -> Vec<String> {
        capture_of(&self.captured).clone()
    }

    /// The number of connections the service accepted so far.
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::Relaxed)
    }

    /// Waits for the next accepted connection.
    async fn await_reached(&self) {
        self.reached.notified().await;
    }

    /// Aborts the accepting task and waits for it to end: the task is cancelled, which is not a failure.
    async fn stop(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            match timeout(EXCHANGE_TIMEOUT, task)
                .await
                .expect("fake service exits within its deadline")
            {
                Ok(result) => result.expect("fake service exchanges succeeded"),
                Err(error) => assert!(error.is_cancelled(), "fake service failed: {error}"),
            }
        }
    }
}

impl Drop for FakeService {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Locks the capture of `captured`, recovering the data of a poisoned lock: the only mutation is one push that cannot
/// panic, so the vector stays consistent.
fn capture_of(captured: &Mutex<Vec<String>>) -> MutexGuard<'_, Vec<String>> {
    captured.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Accepts at most `limit` connections on `listener`, answering each with one bounded exchange and counting it.
async fn serve_requests(
    listener: UnixListener,
    limit: usize,
    captured: Arc<Mutex<Vec<String>>>,
    accepted: Arc<AtomicUsize>,
    reached: Arc<Notify>,
) -> Result<(), TestError> {
    for _ in 0..limit {
        let (stream, _peer) = listener.accept().await?;
        accepted.fetch_add(1, Ordering::Relaxed);
        reached.notify_one();
        timeout(EXCHANGE_TIMEOUT, serve_exchange(stream, &captured)).await??;
    }
    Ok(())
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

/// Asserts that the raw request line names `verb` and carries exactly `credential` as its credential.
fn assert_request_carries(line: &str, verb: &str, credential: &str) {
    let request: serde_json::Value = serde_json::from_str(line).expect("the request is one JSON line");
    assert_eq!(
        request.get("verb").and_then(serde_json::Value::as_str),
        Some(verb),
        "the request names the asked verb"
    );
    assert_eq!(
        request.get("token").and_then(serde_json::Value::as_str),
        Some(credential),
        "the request carries the current credential"
    );
}

/// Every verb of the host client carries the credential of the supervisor's private directory: the notify, the status and
/// the restart request all present the credential that is on disk when they are sent.
#[tokio::test]
async fn every_verb_carries_the_current_supervisor_credential() {
    let fixture = Fixture::make().expect("the fixture");
    fixture.write_credential(FIRST_CREDENTIAL).expect("the credential file");
    let service = fixture.start_fake(3).expect("the fake host service");
    let host = fixture.client();

    let notify_answer = timeout(
        REQUEST_TIMEOUT,
        Host::notify(&host, "limited", "the supervisor is limited"),
    )
    .await
    .expect("the notify request finished")
    .expect("the notify request was answered");
    assert_eq!(notify_answer, ExitCode::SUCCESS, "the notify request was answered");
    let requests = service.captured();
    assert_eq!(requests.len(), 1, "the notify verb made one request");
    assert_request_carries(requests.last().expect("the notify request"), "notify", FIRST_CREDENTIAL);

    let status_answer = timeout(REQUEST_TIMEOUT, Host::status(&host))
        .await
        .expect("the status request finished")
        .expect("the status request was answered");
    assert_eq!(status_answer, ExitCode::SUCCESS, "the status request was answered");
    let requests = service.captured();
    assert_eq!(requests.len(), 2, "the two verbs made one request each");
    assert_request_carries(requests.last().expect("the status request"), "status", FIRST_CREDENTIAL);

    let restart_answer = timeout(REQUEST_TIMEOUT, Host::restart(&host))
        .await
        .expect("the restart request finished")
        .expect("the restart request was answered");
    assert_eq!(restart_answer, ExitCode::SUCCESS, "the restart request was answered");
    let requests = service.captured();
    assert_eq!(requests.len(), 3, "the three verbs made one request each");
    assert_request_carries(
        requests.last().expect("the restart request"),
        "restart",
        FIRST_CREDENTIAL,
    );

    service.stop().await;
}

/// The credential is read again for every request: a rotated credential is carried by the next request, and the
/// previous one is not.
#[tokio::test]
async fn a_rotated_credential_is_carried_by_the_next_request() {
    let fixture = Fixture::make().expect("the fixture");
    fixture
        .write_credential(FIRST_CREDENTIAL)
        .expect("the first credential file");
    let service = fixture.start_fake(2).expect("the fake host service");
    let host = fixture.client();

    let notify_answer = timeout(
        REQUEST_TIMEOUT,
        Host::notify(&host, "limited", "the supervisor is limited"),
    )
    .await
    .expect("the notify request finished")
    .expect("the notify request was answered");
    assert_eq!(notify_answer, ExitCode::SUCCESS, "the notify request was answered");
    let requests = service.captured();
    assert_eq!(requests.len(), 1, "the notify verb made one request");
    assert_request_carries(requests.last().expect("the notify request"), "notify", FIRST_CREDENTIAL);

    fixture
        .write_credential(SECOND_CREDENTIAL)
        .expect("the rotated credential file");
    let status_answer = timeout(REQUEST_TIMEOUT, Host::status(&host))
        .await
        .expect("the status request finished")
        .expect("the status request was answered");
    assert_eq!(status_answer, ExitCode::SUCCESS, "the status request was answered");
    let requests = service.captured();
    assert_eq!(requests.len(), 2, "the two verbs made one request each");
    let status_request = requests.last().expect("the status request");
    assert_request_carries(status_request, "status", SECOND_CREDENTIAL);
    assert!(
        !status_request.contains(FIRST_CREDENTIAL),
        "the previous credential was carried again"
    );

    service.stop().await;
}

/// A missing private credential refuses the request before it connects: the host service is never reached.
#[tokio::test]
async fn a_missing_credential_refuses_the_request_before_it_connects() {
    let fixture = Fixture::make().expect("the fixture");
    let service = fixture.start_fake(1).expect("the fake host service");
    let host = fixture.client();

    let outcome = timeout(
        REQUEST_TIMEOUT,
        Host::notify(&host, "limited", "the supervisor is limited"),
    )
    .await
    .expect("the notify request finished");
    let Err(_error) = outcome else {
        panic!("the request without a credential was answered");
    };
    assert_eq!(service.accepted(), 0, "the client connected without its credential");
    let _error = timeout(OBSERVE_TIMEOUT, service.await_reached())
        .await
        .expect_err("the client connected without its credential");

    service.stop().await;
}
