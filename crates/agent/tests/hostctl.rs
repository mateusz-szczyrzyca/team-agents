//! `agent hostctl` as processes: the service runs with a fake notify command and a configuration of its own, and its
//! client sends it one request per run. Nothing here touches the host: the notify command is a script in a temporary
//! directory.

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use tokio::process::{Child, Command as ProcessCommand};

/// Errors from the isolated process fixture.
type TestError = Box<dyn Error + Send + Sync>;

/// The longest a process or a wait of this fixture may take.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// How often a wait looks at the state it waits for.
const POLL: Duration = Duration::from_millis(20);

/// A running `agent hostctl serve` with a fake notify command, in a temporary directory.
struct Service {
    /// The directory the fixture lives in; it is removed with the fixture.
    _dir: tempfile::TempDir,
    /// The socket the service listens on.
    socket: PathBuf,
    /// Where the fake notify command copies the file it is given.
    received: PathBuf,
    /// The service; it is killed when the fixture is dropped.
    _child: Child,
}

impl Service {
    /// Starts the service with a configuration that has every key of the design, and waits until its socket exists.
    async fn start() -> Result<Self, TestError> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let socket = root.join("hostctl").join("hostctl.sock");
        let received = root.join("received.txt");
        let notify = root.join("notify.sh");
        std::fs::write(&notify, format!("#!/bin/sh\ncp \"$1\" \"{}\"\n", received.display()))?;
        std::fs::set_permissions(&notify, std::fs::Permissions::from_mode(0o755))?;
        let config = root.join("hostctl.toml");
        std::fs::write(
            &config,
            format!(
                "socket = \"{}\"\nagents_home = \"{}\"\nunits = []\nclone = \"{}\"\nimage = \"localhost/team-agents\"\n\
                 build = [\"true\"]\nnotify = [\"{}\"]\nwait_minutes = 1\nrestarts_per_hour = 4\nallow_force = false\n",
                socket.display(),
                root.display(),
                root.display(),
                notify.display(),
            ),
        )?;
        let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
            .args(["hostctl", "serve", "--config"])
            .arg(&config)
            .kill_on_drop(true)
            .spawn()?;
        wait_until(|| socket.exists()).await?;
        Ok(Self {
            _dir: dir,
            socket,
            received,
            _child: child,
        })
    }

    /// Runs `agent hostctl <args>` against this service's socket and returns its output.
    async fn client(&self, args: &[&str]) -> Result<std::process::Output, TestError> {
        let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
        command
            .args(["hostctl"])
            .args(args)
            .arg("--socket")
            .arg(&self.socket)
            .kill_on_drop(true);
        Ok(tokio::time::timeout(IO_TIMEOUT, command.output()).await??)
    }
}

/// Waits until `ready` holds, and fails when it does not hold within [`IO_TIMEOUT`].
async fn wait_until(ready: impl Fn() -> bool) -> Result<(), TestError> {
    let deadline = tokio::time::Instant::now() + IO_TIMEOUT;
    while !ready() {
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("the state did not come within {IO_TIMEOUT:?}").into());
        }
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

/// The exit status of a client run, as a number, when it has one.
fn code(output: &std::process::Output) -> Option<i32> {
    output.status.code()
}

#[tokio::test]
async fn notify_passes_a_file_to_the_notify_command() -> Result<(), TestError> {
    let service = Service::start().await?;

    let output = service
        .client(&["notify", "--title", "A title", "--text", "The text"])
        .await?;

    assert_eq!(code(&output), Some(0));
    assert_eq!(std::fs::read_to_string(&service.received)?, "A title\n\nThe text\n");
    Ok(())
}

/// A running service whose notify command waits until the test lets it go.
struct HeldService {
    /// The service; it is killed when the fixture is dropped.
    service: Service,
    /// A file the notify command creates when it starts.
    started: PathBuf,
    /// A file the test creates to let the notify command finish.
    release: PathBuf,
}

impl HeldService {
    /// Starts a service whose notify command creates `started`, waits for `release`, and then copies the file it is
    /// given to `received`.
    async fn start() -> Result<Self, TestError> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let socket = root.join("hostctl").join("hostctl.sock");
        let received = root.join("received.txt");
        let started = root.join("started");
        let release = root.join("release");
        let notify = root.join("notify.sh");
        std::fs::write(
            &notify,
            format!(
                "#!/bin/sh\ntouch \"{}\"\nwhile [ ! -e \"{}\" ]; do sleep 0.02; done\ncp \"$1\" \"{}\"\n",
                started.display(),
                release.display(),
                received.display(),
            ),
        )?;
        std::fs::set_permissions(&notify, std::fs::Permissions::from_mode(0o755))?;
        let config = root.join("hostctl.toml");
        std::fs::write(
            &config,
            format!(
                "socket = \"{}\"\nagents_home = \"{}\"\nunits = []\nclone = \"{}\"\nimage = \"localhost/team-agents\"\n\
                 build = [\"true\"]\nnotify = [\"{}\"]\nwait_minutes = 1\nrestarts_per_hour = 4\nallow_force = false\n",
                socket.display(),
                root.display(),
                root.display(),
                notify.display(),
            ),
        )?;
        let child = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
            .args(["hostctl", "serve", "--config"])
            .arg(&config)
            .kill_on_drop(true)
            .spawn()?;
        wait_until(|| socket.exists()).await?;
        Ok(Self {
            service: Service {
                _dir: dir,
                socket,
                received,
                _child: child,
            },
            started,
            release,
        })
    }
}

#[tokio::test]
async fn a_second_request_while_one_runs_is_refused_with_75() -> Result<(), TestError> {
    let held = HeldService::start().await?;
    let first = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
        .args(["hostctl", "notify", "--title", "First", "--text", "one", "--socket"])
        .arg(&held.service.socket)
        .kill_on_drop(true)
        .spawn()?;
    wait_until(|| held.started.exists()).await?;

    let second = held
        .service
        .client(&["notify", "--title", "Second", "--text", "two"])
        .await?;

    assert_eq!(code(&second), Some(75));
    assert!(
        std::str::from_utf8(&second.stdout)?.contains("notify is running"),
        "the refusal names the request that runs"
    );
    std::fs::write(&held.release, "")?;
    let first = tokio::time::timeout(IO_TIMEOUT, first.wait_with_output()).await??;
    assert_eq!(code(&first), Some(0));
    Ok(())
}

#[tokio::test]
async fn notify_refuses_an_oversized_text_and_names_the_bound() -> Result<(), TestError> {
    let service = Service::start().await?;
    let text = "x".repeat(8 * 1024 + 1);

    let output = service
        .client(&["notify", "--title", "A title", "--text", &text])
        .await?;

    assert_eq!(code(&output), Some(1));
    assert!(
        std::str::from_utf8(&output.stdout)?.contains("the most is 8192"),
        "the refusal names the bound"
    );
    assert!(!service.received.exists(), "a refused text reaches no notify command");
    Ok(())
}

#[tokio::test]
async fn notify_is_refused_past_the_hourly_limit() -> Result<(), TestError> {
    let service = Service::start().await?;
    for sent in 1..=30 {
        let output = service
            .client(&["notify", "--title", "A title", "--text", &format!("notice {sent}")])
            .await?;
        assert_eq!(code(&output), Some(0), "notification {sent} of the hour is admitted");
    }

    let output = service
        .client(&["notify", "--title", "A title", "--text", "one too many"])
        .await?;

    assert_eq!(code(&output), Some(75));
    assert!(
        std::str::from_utf8(&output.stdout)?.contains("limit of 30 notifications an hour"),
        "the refusal names the limit"
    );
    Ok(())
}

#[tokio::test]
async fn status_reports_a_daemon_that_does_not_answer() -> Result<(), TestError> {
    let service = Service::start().await?;

    let output = service.client(&["status"]).await?;

    assert_eq!(code(&output), Some(0));
    assert!(
        std::str::from_utf8(&output.stdout)?.contains("daemon: not answering"),
        "the status says that the daemon does not answer"
    );
    Ok(())
}
