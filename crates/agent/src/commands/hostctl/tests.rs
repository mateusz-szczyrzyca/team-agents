//! Unit tests of the report of `agent hostctl status`.

use std::io::{self, Write};
use std::path::Path;

use agent_core::protocol::Versions;

use super::status::daemon_line;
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

/// A configuration that names a socket and an `AGENTS_HOME` under `dir`, with every key that `hostctl.toml` takes.
fn configuration(dir: &Path) -> String {
    format!(
        "socket = {socket:?}\n\
         agents_home = {home:?}\n\
         units = [\"team-agents-daemon.service\"]\n\
         clone = {clone:?}\n\
         image = \"localhost/team-agents\"\n\
         build = [\"true\"]\n\
         notify = [\"true\"]\n\
         wait_minutes = 240\n\
         restarts_per_hour = 4\n\
         allow_force = false\n",
        socket = dir.join("hostctl.sock").to_string_lossy().into_owned(),
        home = dir.join("home").to_string_lossy().into_owned(),
        clone = dir.join("clone").to_string_lossy().into_owned(),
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
