//! Run credentials captured from the real command process environment.

use std::error::Error;
use std::time::Duration;

use agent_core::protocol::{Client, Command, ControlToken, Frame, Reply, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::process::Command as ProcessCommand;

/// Errors from the isolated process and socket fixture.
type TestError = Box<dyn Error + Send + Sync>;

/// Maximum duration of an external process or socket operation in this fixture.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn real_command_captures_matching_run_credentials_without_reading_the_owner_token() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    tokio::fs::create_dir(home.join("control.token")).await?;
    let listener = UnixListener::bind(home.join("agent.sock"))?;
    let task = "task-20261111-193002-k3x9";
    let token = "process-run-secret";
    let server = async {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).await?;
        let request = Request::from_line_negotiated(&line)?.0;
        let response = Frame::Response(Response::ok(request.id, Reply::Teams { teams: vec![] })).to_line()?;
        writer.write_all(response.as_bytes()).await?;
        Ok::<_, TestError>(request)
    };
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .args(["status", "--json"])
        .current_dir(&home)
        .env("AGENTS_HOME", &home)
        .env("AGENT_RUN_HOME", &home)
        .env("AGENT_RUN_TASK", task)
        .env("AGENT_RUN_TOKEN", token)
        .kill_on_drop(true);
    let (output, request) = tokio::join!(
        tokio::time::timeout(IO_TIMEOUT, command.output()),
        tokio::time::timeout(IO_TIMEOUT, server),
    );
    let output = output??;
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8(output.stderr)?);
    let request = request??;
    assert_eq!(request.client, Client::Run { task: task.parse()? });
    assert_eq!(request.token, Some(ControlToken::new(token.to_owned())));
    assert!(matches!(request.command, Command::Status(_)));
    Ok(())
}
