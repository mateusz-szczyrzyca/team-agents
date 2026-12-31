//! Unit tests of the report of `agent hostctl status`.

use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use agent_core::protocol::Versions;

use super::notify::send;
use super::serve::run_notify;
use super::status::report;
use super::status::{Answer, answer, daemon_line};
use super::{HostctlError, HostctlVerb, StatusArgs, execute};

/// The versions of the fixture: each crate has its own number.
fn versions() -> Versions {
    Versions {
        agent: "1.2.3".to_owned(),
        agent_core: "1.2.4".to_owned(),
        agent_runtime: "1.2.5".to_owned(),
        agent_web: "1.2.6".to_owned(),
    }
}

#[test]
fn daemon_line_names_the_versions_of_the_four_crates() {
    assert_eq!(
        daemon_line(Some(&versions())),
        "daemon answers: agent 1.2.3 · agent-core 1.2.4 · agent-runtime 1.2.5 · agent-web 1.2.6"
    );
}

#[test]
fn daemon_line_says_when_the_daemon_did_not_tell_its_versions() {
    assert_eq!(daemon_line(None), "daemon answers, its versions are not told");
}

/// A daemon that accepts the connection but never answers is alive and busy, not silent.
#[tokio::test(start_paused = true)]
async fn a_daemon_that_does_not_answer_in_time_is_busy_not_silent() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket)?;
    let holder = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await?;
        std::future::pending::<()>().await;
        Ok::<(), io::Error>(())
    });
    let result = answer(&socket).await;
    holder.abort();
    assert!(
        matches!(&result, Answer::Busy(text) if text.starts_with("daemon is alive but busy at")),
        "{result:?}"
    );
    Ok(())
}

/// A socket nobody listens on means the daemon is not running: silent.
#[tokio::test]
async fn a_socket_nobody_listens_on_is_silent() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("agent.sock");
    let result = answer(&socket).await;
    assert!(
        matches!(&result, Answer::Silent(text) if text.starts_with("daemon does not answer at")),
        "{result:?}"
    );
    Ok(())
}

/// A daemon that accepts and closes without an answer is silent, not busy.
#[tokio::test(start_paused = true)]
async fn a_daemon_that_closes_without_an_answer_is_silent() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket)?;
    let holder = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        drop(stream);
        Ok::<(), io::Error>(())
    });
    let result = answer(&socket).await;
    holder.abort();
    assert!(
        matches!(&result, Answer::Silent(text) if text.starts_with("daemon does not answer at")),
        "{result:?}"
    );
    Ok(())
}

/// The local report writes the busy text and exits 0 for a daemon that never answers in time.
#[tokio::test(start_paused = true)]
async fn the_local_report_exits_zero_for_a_busy_daemon() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket)?;
    let holder = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await?;
        std::future::pending::<()>().await;
        Ok::<(), io::Error>(())
    });
    let mut out = Vec::new();
    let exit = report(&socket, &mut out).await?;
    holder.abort();
    assert_eq!(exit, std::process::ExitCode::SUCCESS);
    let text = String::from_utf8(out)?;
    assert!(text.starts_with("daemon is alive but busy at"), "{text:?}");
    Ok(())
}

/// A listener whose backlog is full refuses the connection; the slow error is alive-but-busy for status.
#[tokio::test]
async fn a_full_backlog_is_reported_as_alive_but_busy() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket)?;
    let mut held = Vec::new();
    loop {
        match tokio::net::UnixStream::connect(&socket).await {
            Ok(stream) => held.push(stream),
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");
                break;
            }
        }
        assert!(held.len() < 10_000, "the listener's backlog never filled");
    }
    let result = answer(&socket).await;
    drop(held);
    drop(listener);
    let text = match result {
        Answer::Busy(text) => text,
        other => panic!("expected busy, got {other:?}"),
    };
    assert!(text.starts_with("daemon is alive but busy at"), "{text:?}");
    assert!(
        text.contains("cannot connect to the daemon at"),
        "the busy answer must come from the full-backlog connect error, not the timeout: {text:?}"
    );
    Ok(())
}

/// A configuration that names a socket and an `AGENTS_HOME` under `dir`, with every key that `hostctl.toml` takes.
fn configuration(dir: &Path) -> String {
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
        home = dir.join("home").to_string_lossy().into_owned(),
    )
}

/// The verb `agent hostctl status --config <file>`.
fn status_verb(config: &Path) -> HostctlVerb {
    HostctlVerb::Status(StatusArgs {
        config: config.to_path_buf(),
    })
}

/// A writer whose every write fails, as a closed pipe does.
struct FailingWrite;

impl Write for FailingWrite {
    /// Refuses every write.
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("the pipe is closed"))
    }

    /// Nothing is buffered, so there is nothing to flush.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer that takes every write and fails the flush, as a full disk does at the end of a report.
struct FailingFlush;

impl Write for FailingFlush {
    /// Takes every write.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    /// Refuses the flush.
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("the disk is full"))
    }
}

#[test]
fn a_configuration_with_an_unknown_key_is_a_parse_error() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("hostctl.toml");
    std::fs::write(&config, format!("{}unknown_key = 1\n", configuration(dir.path())))?;
    let mut out = Vec::new();
    let result = execute(status_verb(&config), &mut out);
    assert!(matches!(result, Err(HostctlError::Parse { .. })));
    assert_eq!(out, Vec::<u8>::new());
    Ok(())
}

#[test]
fn a_report_that_cannot_be_written_is_an_output_error() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("hostctl.toml");
    std::fs::write(&config, configuration(dir.path()))?;
    let result = execute(status_verb(&config), &mut FailingWrite);
    assert!(matches!(result, Err(HostctlError::Output(_))));
    Ok(())
}

#[test]
fn a_report_whose_flush_fails_is_an_output_error() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("hostctl.toml");
    std::fs::write(&config, configuration(dir.path()))?;
    let result = execute(status_verb(&config), &mut FailingFlush);
    assert!(matches!(result, Err(HostctlError::Output(_))));
    Ok(())
}

/// Writes a notify command that runs far longer than the bounds of these tests: it only ends when it is stopped.
fn slow_script(dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let script = dir.join("slow.sh");
    std::fs::write(&script, "#!/bin/sh\nsleep 30\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

/// A notify command that runs longer than its bound is stopped, and the failure is the timeout.
#[tokio::test]
async fn a_notify_command_that_outlives_its_bound_is_stopped() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let script = slow_script(dir.path())?;
    let notification = dir.path().join("notification.txt");
    let result = run_notify(
        &[script.to_string_lossy().into_owned()],
        &notification,
        Duration::from_millis(200),
    )
    .await;
    assert!(
        matches!(result, Err(super::serve::NotifyError::Timeout { .. })),
        "{result:?}"
    );
    Ok(())
}

/// The notify command leads a process group of its own: a timeout stops it together with the processes it started.
#[tokio::test]
async fn the_notify_command_leads_its_own_process_group() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("group.sh");
    // The script writes its process ID and its process group, read from /proc, to the file it is given with `.stat`.
    std::fs::write(
        &script,
        r#"#!/bin/sh
awk '{ print $1, $5 }' /proc/$$/stat > "$1.stat"
"#,
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let notification = dir.path().join("notification.txt");
    run_notify(
        &[script.to_string_lossy().into_owned()],
        &notification,
        Duration::from_secs(10),
    )
    .await?;
    let stat = std::fs::read_to_string(dir.path().join("notification.txt.stat"))?;
    let mut fields = stat.split_whitespace();
    let pid = fields.next();
    let group = fields.next();
    assert_eq!(pid, group, "the process ID and the group of the command: {stat}");
    Ok(())
}

/// The state letter of a process from `/proc/<pid>/stat`, or `None` when the process is gone. The state is the first
/// field after the command name, which is in parentheses and may hold spaces.
fn process_state(pid: i32) -> Result<Option<char>, Box<dyn std::error::Error>> {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(source.into()),
    };
    let (_, after_name) = stat
        .rsplit_once(')')
        .ok_or_else(|| format!("no command name in /proc/{pid}/stat: {stat:?}"))?;
    Ok(after_name
        .split_whitespace()
        .next()
        .and_then(|state| state.chars().next()))
}

/// A notify command that outlives its bound takes the processes it started with it: a child that is still running
/// after the timeout is a leak. A zombie has stopped, and the init of a container may leave it unreaped.
#[tokio::test]
async fn a_notify_command_that_outlives_its_bound_leaves_no_child_running() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("parent.sh");
    // The script starts a long child, writes its process ID to `<notification>.child`, and waits for it.
    std::fs::write(&script, "#!/bin/sh\nsleep 300 &\necho $! > \"$1.child\"\nwait\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let notification = dir.path().join("notification.txt");
    let result = run_notify(
        &[script.to_string_lossy().into_owned()],
        &notification,
        Duration::from_secs(2),
    )
    .await;
    assert!(
        matches!(result, Err(super::serve::NotifyError::Timeout { .. })),
        "{result:?}"
    );
    let child_file = dir.path().join("notification.txt.child");
    let pid: i32 = std::fs::read_to_string(child_file)?.trim().parse()?;
    // The kill is sent at the timeout and takes effect a moment later: wait for the child to stop.
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match process_state(pid) {
                Ok(None | Some('Z' | 'X')) => return Ok::<(), Box<dyn std::error::Error>>(()),
                Ok(Some(_)) => tokio::time::sleep(Duration::from_millis(20)).await,
                Err(error) => return Err(error),
            }
        }
    })
    .await;
    assert!(
        matches!(stopped, Ok(Ok(()))),
        "the child {pid} still runs after the timeout: {stopped:?}"
    );
    Ok(())
}

/// A service that accepts a connection and never answers makes the client give up at its bound: `NoAnswer`.
#[tokio::test]
async fn a_service_that_gives_no_answer_is_reported_as_no_answer() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("hostctl.sock");
    let listener = tokio::net::UnixListener::bind(&socket)?;
    let holder = tokio::spawn(async move {
        // The connection stays open and nothing is written to it.
        let (_stream, _) = listener.accept().await?;
        std::future::pending::<()>().await;
        Ok::<(), io::Error>(())
    });
    let mut out = Vec::new();
    let result = send(&socket, "t", "x", &mut out, Duration::from_millis(200)).await;
    holder.abort();
    assert!(
        matches!(
            result,
            Err(HostctlError::Notify(super::notify::NotifyError::NoAnswer { .. }))
        ),
        "{result:?}"
    );
    Ok(())
}
