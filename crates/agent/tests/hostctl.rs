//! `agent hostctl status` as a process: it reads `hostctl.toml`, asks the daemon of the `agents_home` it names and prints
//! what it says. The daemon is a fake that speaks the control protocol on the daemon's socket.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::Obligation;
use agent_core::protocol::{Command, Frame, Reply, Request, Response, Versions};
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

/// The configuration of the fixture: every key, with the socket and the `AGENTS_HOME` in `dir`.
fn configuration(dir: &Path, agents_home: &Path) -> String {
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
        home = agents_home.to_string_lossy().into_owned(),
        clone = dir.join("clone").to_string_lossy().into_owned(),
    )
}

/// The versions the fake daemon reports.
fn versions() -> Versions {
    Versions {
        agent: "1.2.3".to_owned(),
        agent_core: "1.2.4".to_owned(),
        agent_runtime: "1.2.5".to_owned(),
        agent_web: "1.2.6".to_owned(),
    }
}

/// What the fake daemon answers to one command: the versions with a status request, the blockers with a restart check.
fn answer(request: &Request, blockers: &[RestartBlocker]) -> Result<Response, TestError> {
    match &request.command {
        Command::Status(_) => {
            let mut response = Response::ok(request.id, Reply::Teams { teams: vec![] });
            response.daemon_versions = Some(versions());
            Ok(response)
        }
        Command::RestartCheck => Ok(Response::ok(
            request.id,
            Reply::RestartCheck {
                blockers: blockers.to_vec(),
            },
        )),
        other => Err(format!("the fake daemon was not asked for this command: {other:?}").into()),
    }
}

/// Serves the control protocol on `listener` until the task is aborted: every line is one request, answered in the
/// format the request asks for.
async fn serve(listener: UnixListener, blockers: Vec<RestartBlocker>) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            let (request, format) = Request::from_line_negotiated(&line)
                .map_err(|error| format!("the fake daemon cannot read a request: {error}"))?;
            let response = answer(&request, &blockers)?;
            let text = Frame::Response(response).to_line_for(format)?;
            writer.write_all(text.as_bytes()).await?;
        }
    }
}

/// Runs `agent hostctl status --config` against a fake daemon that answers `blockers` (or none is started when
/// `answering` is false), and returns the exit code and the standard output.
async fn status_against(answering: bool, blockers: Vec<RestartBlocker>) -> Result<(Option<i32>, String), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let config = root.join("hostctl.toml");
    std::fs::write(&config, configuration(&root, &home))?;
    let server = if answering {
        let listener = UnixListener::bind(home.join("agent.sock"))?;
        Some(tokio::spawn(serve(listener, blockers)))
    } else {
        None
    };
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_agent"));
    command
        .arg("hostctl")
        .arg("status")
        .arg("--config")
        .arg(&config)
        .current_dir(&root)
        .kill_on_drop(true);
    let output = tokio::time::timeout(IO_TIMEOUT, command.output()).await??;
    if let Some(server) = server {
        server.abort();
    }
    Ok((output.status.code(), String::from_utf8(output.stdout)?))
}

#[tokio::test]
async fn status_reports_a_daemon_that_does_not_answer() -> Result<(), TestError> {
    let (code, stdout) = status_against(false, vec![]).await?;
    assert_eq!(code, Some(1));
    assert!(stdout.starts_with("daemon does not answer"), "stdout was {stdout:?}");
    Ok(())
}

#[tokio::test]
async fn status_reports_the_versions_and_nothing_to_cut() -> Result<(), TestError> {
    let (code, stdout) = status_against(true, vec![]).await?;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        "daemon answers: agent 1.2.3 · agent-core 1.2.4 · agent-runtime 1.2.5 · agent-web 1.2.6\nnothing would be cut\n"
    );
    Ok(())
}

#[tokio::test]
async fn status_lists_the_blockers_of_a_restart() -> Result<(), TestError> {
    let blockers = vec![
        RestartBlocker::Run { task: TASK.parse()? },
        RestartBlocker::Harness {
            round: ROUND.parse()?,
            obligation: Obligation::Gate,
        },
    ];
    let (code, stdout) = status_against(true, blockers).await?;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        format!(
            "daemon answers: agent 1.2.3 · agent-core 1.2.4 · agent-runtime 1.2.5 · agent-web 1.2.6\n\
             {TASK}  a run is in progress\n\
             {ROUND}  the harness owes a gate\n"
        )
    );
    Ok(())
}

#[tokio::test]
async fn status_refuses_a_missing_configuration() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let missing: PathBuf = root.join("missing.toml");
    let output = tokio::time::timeout(
        IO_TIMEOUT,
        ProcessCommand::new(env!("CARGO_BIN_EXE_agent"))
            .arg("hostctl")
            .arg("status")
            .arg("--config")
            .arg(&missing)
            .current_dir(&root)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    Ok(())
}
