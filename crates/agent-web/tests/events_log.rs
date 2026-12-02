//! The `agent-web` binary reports a watcher that cannot start on its standard error, once, and still sends ticks.

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// The warning of the hub when the watch of `state.json` cannot start.
const WARNING: &str = "state.json changes are not seen";

/// A port nothing listens on now: bound to learn it, then released.
fn free_port() -> Result<u16, Box<dyn Error>> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

#[tokio::test]
async fn an_unwatchable_home_gives_one_warning_on_stderr_and_the_stream_still_ticks() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let port = free_port()?;
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"127.0.0.1:{port}\"\n"),
    )?;
    std::fs::write(directory.path().join("state.json"), "{}")?;
    // Traversable but not readable: the files in it can be opened, a watch of the directory is refused.
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o311))?;
    let unreadable = std::fs::read_dir(directory.path()).is_err();
    let logs = tempfile::tempdir()?;
    let log = logs.path().join("agent-web.log");
    let stderr = std::fs::File::create(&log)?;
    // Killed when the test ends, however it ends.
    let _child = tokio::process::Command::new(env!("CARGO_BIN_EXE_agent-web"))
        .arg("serve")
        .env("AGENTS_HOME", directory.path())
        .stdout(Stdio::null())
        .stderr(stderr)
        .kill_on_drop(true)
        .spawn()?;
    let restore = || std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o755));
    assert!(
        unreadable,
        "the test needs a user that cannot read a directory without its read bit (not root)"
    );

    let started = Instant::now();
    let mut response = loop {
        match reqwest::get(format!("http://127.0.0.1:{port}/events")).await {
            Ok(response) => break response,
            Err(error) if started.elapsed() < Duration::from_secs(20) => {
                assert!(error.is_connect(), "{error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error.into()),
        }
    };
    let chunk = tokio::time::timeout(Duration::from_secs(5), response.chunk()).await??;
    let first = String::from_utf8_lossy(&chunk.ok_or("the stream ended")?).into_owned();
    restore()?;
    let text = std::fs::read_to_string(&log)?;

    assert!(first.contains("event: tick"), "{first}");
    assert_eq!(text.matches(WARNING).count(), 1, "{text}");
    assert!(text.contains("WARN"), "{text}");
    assert!(
        text.contains("ermission denied"),
        "the warning must name the system's reason: {text}"
    );
    Ok(())
}
