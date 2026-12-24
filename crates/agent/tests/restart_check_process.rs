//! `agent restart-check` as a process: it asks the daemon's socket and prints what a restart would cut, with an exit
//! status of 0 for nothing, 75 for blockers and 1 when the daemon does not answer.

use std::error::Error;
use std::time::Duration;

use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::Obligation;
use agent_core::protocol::{Command, Frame, Reply, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::process::Command as ProcessCommand;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// The task of the run that blocks a restart in the fixture.
const TASK: &str = "task-20261111-153001-k3x9";

/// The round whose gate the harness owes in the fixture.
const ROUND: &str = "round-20261111-153001-q1w2";

/// Runs `agent restart-check` against a fake daemon that answers `blockers`, and returns the exit code, the standard
/// output and the request the daemon received.
async fn restart_check_against(blockers: Vec<RestartBlocker>) -> Result<(Option<i32>, String, Request), TestError> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let server = async {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).await?;
        let request = Request::from_line_negotiated(&line)?.0;
        let reply = Reply::RestartCheck { blockers };
        let response = Frame::Response(Response::ok(request.id, reply)).to_line()?;
        writer.write_all(response.as_bytes()).await?;
        Ok::<_, TestError>(request)
    };
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("restart-check")
        .current_dir(&home)
        .env("AGENTS_HOME", &home)
        .kill_on_drop(true);
    let (output, request) = tokio::join!(
        tokio::time::timeout(IO_TIMEOUT, command.output()),
        tokio::time::timeout(IO_TIMEOUT, server),
    );
    let output = output??;
    let request = request??;
    Ok((output.status.code(), String::from_utf8(output.stdout)?, request))
}

#[tokio::test]
async fn restart_check_exits_75_with_blockers_and_0_without() -> Result<(), TestError> {
    let (code, stdout, request) = restart_check_against(vec![]).await?;
    assert!(matches!(request.command, Command::RestartCheck));
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "nothing would be cut\n");

    let blockers = vec![
        RestartBlocker::Run { task: TASK.parse()? },
        RestartBlocker::Harness {
            round: ROUND.parse()?,
            obligation: Obligation::Gate,
        },
    ];
    let (code, stdout, request) = restart_check_against(blockers).await?;
    assert!(matches!(request.command, Command::RestartCheck));
    assert_eq!(code, Some(75));
    assert_eq!(
        stdout,
        format!("{TASK}  a run is in progress\n{ROUND}  the harness owes a gate\n")
    );
    Ok(())
}

#[tokio::test]
async fn restart_check_exits_1_when_the_daemon_does_not_answer() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("restart-check")
        .current_dir(&home)
        .env("AGENTS_HOME", &home)
        .kill_on_drop(true);
    let output = tokio::time::timeout(IO_TIMEOUT, command.output()).await??;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    Ok(())
}
