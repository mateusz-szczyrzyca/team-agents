//! The log of a task page: `GET /task/<id>/log` streams `agent log --task <id> -n 100000 -f` as server-sent events,
//! and the task page folds it under a `Log` heading that is read only when it is opened.

use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use axum::http::StatusCode;
use tokio::time::Instant;

/// The state of the team pages: an open team with a coordinator, a running member, a queued worker and reviewers.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// A task of the fixture that has a run.
const RUNNING: &str = "task-20261111-193002-k3x9";

/// A task that is not in the fixture.
const UNKNOWN: &str = "task-20261111-000000-zzzz";

/// How long a test waits for the stream or for a process to stop before it fails.
const WAIT: Duration = Duration::from_secs(10);

/// The stand-in for `agent` of the tests: see the comments of the script.
fn fake_agent() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-log-fake.sh")
}

/// The stand-in for `agent` that never stops writing to stdout.
fn flooding_agent() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-log-flood.sh")
}

/// The stand-in for `agent` that writes to stderr and exits with 3.
fn stderr_agent() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-log-stderr.sh")
}

/// A new home in a temporary directory, with the state file `state`.
fn home_with(state: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("state.json"), state)?;
    Ok(directory)
}

/// Serves the dashboard of the home in `directory` with `program` as its `agent` on a local port, and returns the
/// address. The server runs as a task of the test, which ends with the test.
async fn serve(directory: &Path, program: PathBuf) -> Result<SocketAddr, Box<dyn Error>> {
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let router = agent_web::server::router_with_log_program(Home::new(&root), program);
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(address)
}

/// One event of a `text/event-stream` body: its `event:` name, if it has one, and its `data:` lines.
#[derive(Debug, PartialEq, Eq)]
struct Frame {
    /// The `event:` name; `None` for a message without one.
    name: Option<String>,
    /// The `data:` lines of the event, without the prefix, in order.
    data: Vec<String>,
}

/// The complete events of `text`, in order. An event is complete when a blank line ends it; comment lines (keep-alive)
/// make no event.
fn frames(text: &str) -> Vec<Frame> {
    let mut blocks: Vec<&str> = text.split("\n\n").collect();
    // The last block is either empty or still being received: it is not an event yet.
    blocks.pop();
    blocks
        .into_iter()
        .filter_map(|block| {
            let mut name = None;
            let mut data = Vec::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("event: ") {
                    name = Some(value.to_owned());
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data.push(value.to_owned());
                }
            }
            (name.is_some() || !data.is_empty()).then_some(Frame { name, data })
        })
        .collect()
}

/// Reads the body of `response` into `buffer` until `done` accepts the events read so far, and returns them. Fails
/// when the body ends first or when nothing comes for [`WAIT`].
async fn read_until(
    response: &mut reqwest::Response,
    buffer: &mut String,
    done: impl Fn(&[Frame]) -> bool,
) -> Result<Vec<Frame>, Box<dyn Error>> {
    loop {
        let read = frames(buffer);
        if done(&read) {
            return Ok(read);
        }
        let chunk = tokio::time::timeout(WAIT, response.chunk())
            .await
            .map_err(|elapsed| format!("no data from the log stream: {elapsed}"))??;
        let chunk = chunk.ok_or("the log stream ended before the expected events")?;
        buffer.push_str(std::str::from_utf8(&chunk)?);
    }
}

/// The data lines of the events without a name, in order: the lines of the log.
fn log_lines(events: &[Frame]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event.name.is_none())
        .flat_map(|event| event.data.iter().cloned())
        .collect()
}

/// Whether the events hold the end of the stream.
fn has_end(events: &[Frame]) -> bool {
    events.iter().any(|event| event.name.as_deref() == Some("end"))
}

#[tokio::test]
async fn streams_each_line_of_the_log_then_the_exit_status() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), fake_agent()).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream")),
        "the log is an event stream"
    );
    let mut buffer = String::new();
    let before = read_until(&mut response, &mut buffer, |events| log_lines(events).len() >= 3).await?;
    assert_eq!(log_lines(&before), ["line 1", "line 2", "line 3"]);
    assert!(!has_end(&before), "the child is still running: no end yet");

    std::fs::write(directory.path().join("release"), "")?;
    let after = read_until(&mut response, &mut buffer, has_end).await?;
    assert_eq!(log_lines(&after), ["line 1", "line 2", "line 3", "line 4"]);
    let end = after.iter().find(|event| event.name.as_deref() == Some("end"));
    assert_eq!(end.map(|event| event.data.clone()), Some(vec!["exit 0".to_owned()]));
    Ok(())
}

#[tokio::test]
async fn runs_agent_log_for_the_task_with_the_home_of_the_dashboard() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), fake_agent()).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    let mut buffer = String::new();
    read_until(&mut response, &mut buffer, |events| log_lines(events).len() >= 3).await?;

    let argv = std::fs::read_to_string(directory.path().join("argv"))?;
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        ["log", "--task", RUNNING, "-n", "100000", "-f"]
    );
    let env = std::fs::read_to_string(directory.path().join("env"))?;
    assert_eq!(Path::new(&env), directory.path());
    Ok(())
}

#[tokio::test]
async fn a_dropped_stream_stops_the_log_process() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), fake_agent()).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    let mut buffer = String::new();
    read_until(&mut response, &mut buffer, |events| log_lines(events).len() >= 3).await?;
    // The fake waits for `release`, which this test never writes: only the stop of the child can end it.
    let pid = std::fs::read_to_string(directory.path().join("pid"))?;
    let process = Path::new("/proc").join(pid.trim());
    assert!(process.exists(), "the log process runs while the stream is open");

    drop(response);
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.exists() {
        if Instant::now() >= deadline {
            return Err("the log process is still running 5 s after the client went".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test]
async fn a_dropped_stream_of_a_busy_log_leaves_no_process_behind() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), flooding_agent()).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    let mut buffer = String::new();
    read_until(&mut response, &mut buffer, |events| !log_lines(events).is_empty()).await?;
    let pid = std::fs::read_to_string(directory.path().join("pid"))?;
    // A killed child that nobody waited for stays in /proc as a zombie: it must be gone, not just dead.
    let process = Path::new("/proc").join(pid.trim());

    drop(response);
    let deadline = Instant::now() + Duration::from_secs(5);
    while process.exists() {
        if Instant::now() >= deadline {
            return Err("the busy log process is still in /proc 5 s after the client went".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test]
async fn the_end_of_the_stream_holds_the_exit_code_and_the_last_20_lines_of_stderr() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), stderr_agent()).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    let mut buffer = String::new();
    let events = read_until(&mut response, &mut buffer, has_end).await?;

    let end = events
        .iter()
        .find(|event| event.name.as_deref() == Some("end"))
        .ok_or("no end event")?;
    let mut expected = vec!["exit 3".to_owned()];
    expected.extend((6..=24).map(|number| format!("err {number}")));
    expected.push("e f".to_owned());
    assert_eq!(end.data, expected);
    Ok(())
}

#[tokio::test]
async fn a_carriage_return_inside_a_line_does_not_end_the_server_sent_line() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), stderr_agent()).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    let mut buffer = String::new();
    let events = read_until(&mut response, &mut buffer, has_end).await?;

    assert_eq!(log_lines(&events), ["left right"]);
    Ok(())
}

#[tokio::test]
async fn a_fifth_stream_is_refused_until_one_closes() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), fake_agent()).await?;
    let url = format!("http://{address}/task/{RUNNING}/log");

    let mut open = Vec::new();
    for _ in 0..4 {
        let response = reqwest::get(&url).await?;
        assert_eq!(response.status(), StatusCode::OK);
        open.push(response);
    }
    let refused = reqwest::get(&url).await?;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.text().await?, "too many logs followed, close one");

    open.remove(0);
    let deadline = Instant::now() + WAIT;
    loop {
        let response = reqwest::get(&url).await?;
        if response.status() == StatusCode::OK {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("no stream was accepted 10 s after one closed".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn an_unknown_task_has_no_log_and_starts_no_process() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), fake_agent()).await?;

    let response = reqwest::get(format!("http://{address}/task/{UNKNOWN}/log")).await?;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(!directory.path().join("argv").exists(), "no agent log was started");
    // The same route answers for a task of the state, so the 404 is the unknown task's and not a missing route.
    let known = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    assert_eq!(known.status(), StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_program_that_cannot_start_ends_the_stream_without_its_path() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let missing = directory.path().join("no-such-agent");
    let address = serve(directory.path(), missing).await?;

    let mut response = reqwest::get(format!("http://{address}/task/{RUNNING}/log")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let mut buffer = String::new();
    let events = read_until(&mut response, &mut buffer, has_end).await?;

    let end = events.iter().find(|event| event.name.as_deref() == Some("end"));
    assert_eq!(
        end.map(|event| event.data.clone()),
        Some(vec!["cannot start agent log: NotFound".to_owned()])
    );
    assert!(
        !buffer.contains("no-such-agent"),
        "the path of the program is not sent: {buffer}"
    );
    Ok(())
}

#[tokio::test]
async fn the_task_page_folds_the_log_for_its_stream() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let address = serve(directory.path(), fake_agent()).await?;

    let response = reqwest::get(format!("http://{address}/task/{RUNNING}")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await?;

    let fold = format!(
        "<section id=\"log\"><details data-log=\"/task/{RUNNING}/log\"><summary>Log</summary><pre></pre></details></section>"
    );
    assert!(body.contains(&fold), "the task page holds the folded log: {body}");
    Ok(())
}
