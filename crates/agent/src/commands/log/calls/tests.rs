//! Tests of `agent log --calls`: the rows of `outside_calls` as lines and as JSON, and the options it takes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::history::MaxTextBytes;
use agent_core::local_time::Zone;
use agent_runtime::history::HistoryDb;
use agent_runtime::history::{CallQuery, CallRow, CallWindow, Reader};

use super::{Follow, print};
use super::{newest_id, next_page};
use crate::commands::log::rows::CallFormat;
use crate::{Environment, run_in};

/// The task the test rows belong to.
const TASK: &str = "task-20261111-193001-a1b2";
/// Another task, whose rows the filters must leave out.
const OTHER_TASK: &str = "task-20261111-193001-c3d4";

/// One row written straight into `outside_calls` by a test.
struct Call<'a> {
    /// When the call ended, in the stored RFC 3339 form.
    at: &'a str,
    /// The tool: `git`, `agentbus` or `github`.
    tool: &'a str,
    /// The operation label.
    operation: &'a str,
    /// The arguments, as a JSON array.
    args: &'a str,
    /// The task the call was made for.
    task: Option<&'a str>,
    /// The exit code or the status.
    code: Option<i64>,
    /// `ok`, `failed` or `error`.
    outcome: &'a str,
    /// The stored standard output.
    stdout: &'a str,
    /// The stored standard error.
    stderr: &'a str,
}

/// Creates a history in a new temporary directory and returns the directory with the history's path.
fn history() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    (dir, path)
}

/// Writes `rows` into the `outside_calls` of the history at `path`, in the order given.
fn insert(path: &Path, rows: &[Call<'_>]) {
    let connection = rusqlite::Connection::open(path).unwrap();
    for row in rows {
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,\
                 stdout,stdout_bytes,stderr,stderr_bytes) VALUES(?1,?2,?3,?4,NULL,NULL,?5,NULL,5,?6,?7,?8,?9,?10,?11)",
                rusqlite::params![
                    row.at,
                    row.tool,
                    row.operation,
                    row.args,
                    row.task,
                    row.code,
                    row.outcome,
                    row.stdout,
                    i64::try_from(row.stdout.len()).unwrap(),
                    row.stderr,
                    i64::try_from(row.stderr.len()).unwrap(),
                ],
            )
            .unwrap();
    }
}

/// Runs `agent log` with `args` against the history at `path`; returns the status, the standard output and the
/// standard error as text.
fn log(path: &Path, args: &[&str]) -> (ExitCode, String, String) {
    let home = path.parent().unwrap().canonicalize().unwrap();
    let environment = Environment::new(Some(OsString::from(&home)));
    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = run_in(
        &environment,
        ["agent", "log"].into_iter().chain(args.iter().copied()),
        &mut out,
        &mut err,
    )
    .unwrap();
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// The time of `at` as `agent log --utc` prints it.
fn utc(at: &str) -> String {
    Zone::Utc.stamp(at.parse().unwrap())
}

/// Three git calls of the task, one a minute apart, the middle one failed.
fn three_calls() -> [Call<'static>; 3] {
    [
        Call {
            at: "2026-11-15T00:00:00Z",
            tool: "git",
            operation: "fetch",
            args: r#"["fetch","origin","main"]"#,
            task: Some(TASK),
            code: Some(0),
            outcome: "ok",
            stdout: "",
            stderr: "",
        },
        Call {
            at: "2026-11-15T00:01:00Z",
            tool: "git",
            operation: "ls-tree",
            args: r#"["ls-tree","abc123"]"#,
            task: Some(TASK),
            code: Some(128),
            outcome: "failed",
            stdout: "",
            stderr: "fatal: bad object\nmore",
        },
        Call {
            at: "2026-11-15T00:02:00Z",
            tool: "agentbus",
            operation: "board add",
            args: r#"["board","add"]"#,
            task: Some(OTHER_TASK),
            code: Some(0),
            outcome: "ok",
            stdout: "B1",
            stderr: "",
        },
    ]
}

#[test]
fn log_calls_prints_one_line_per_call() {
    let (_dir, path) = history();
    let rows = three_calls();
    insert(&path, &rows);
    let (status, out, err) = log(&path, &["--calls", "--utc"]);
    assert_eq!((status, err.as_str()), (ExitCode::SUCCESS, ""));
    let expected = [
        format!(
            "{}  git  fetch  {TASK}  0  ok  5 ms  fetch origin main",
            utc(rows[0].at)
        ),
        format!(
            "{}  git  ls-tree  {TASK}  128  failed  5 ms  ls-tree abc123",
            utc(rows[1].at)
        ),
        "    fatal: bad object".to_owned(),
        format!(
            "{}  agentbus  board add  {OTHER_TASK}  0  ok  5 ms  board add",
            utc(rows[2].at)
        ),
    ];
    assert_eq!(out.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn log_calls_failed_row_shows_stderr_line() {
    let (_dir, path) = history();
    insert(&path, &three_calls()[1..2]);
    let (status, out, _err) = log(&path, &["--calls", "--utc"]);
    assert_eq!(status, ExitCode::SUCCESS);
    assert_eq!(out.lines().nth(1), Some("    fatal: bad object"));
}

#[test]
fn log_calls_filters_by_task() {
    let (_dir, path) = history();
    insert(&path, &three_calls());
    let (status, out, _err) = log(&path, &["--calls", "--utc", "--task", OTHER_TASK]);
    assert_eq!(status, ExitCode::SUCCESS);
    assert_eq!(out.lines().count(), 1);
    assert!(out.starts_with(&utc("2026-11-15T00:02:00Z")), "{out}");
}

#[test]
fn log_calls_since_until() {
    let (_dir, path) = history();
    let rows = three_calls();
    insert(&path, &rows);
    let (status, out, _err) = log(
        &path,
        &[
            "--calls",
            "--utc",
            "--since",
            "2026-11-15T00:00:30Z",
            "--until",
            "2026-11-15T00:01:30Z",
        ],
    );
    assert_eq!(status, ExitCode::SUCCESS);
    assert_eq!(out.lines().filter(|line| line.contains("ls-tree")).count(), 1);
    assert!(!out.contains("fetch origin"), "{out}");
    assert!(!out.contains("board add"), "{out}");
}

#[test]
fn log_calls_json_is_whole() {
    let (_dir, path) = history();
    insert(&path, &three_calls()[1..2]);
    let (status, out, _err) = log(&path, &["--calls", "--json"]);
    assert_eq!(status, ExitCode::SUCCESS);
    let value: serde_json::Value = serde_json::from_str(out.trim_end()).unwrap();
    assert_eq!(value["tool"], "git");
    assert_eq!(value["operation"], "ls-tree");
    assert_eq!(value["args"], serde_json::json!(["ls-tree", "abc123"]));
    assert_eq!(value["stderr"], "fatal: bad object\nmore");
    assert_eq!(value["stdout"], "");
    assert_eq!(value["code"], 128);
    assert_eq!(value["outcome"], "failed");
    assert_eq!(value["task"], TASK);
}

#[test]
fn log_calls_conflicts_with_round() {
    let (_dir, path) = history();
    let (status, out, err) = log(&path, &["--calls", "--round", "round-20261111-193001-q1w2"]);
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(out, "");
    assert!(err.contains("--round"), "{err}");
}

/// One call of [`TASK`] named `operation`, recorded at the same time as every other test row.
fn call_of(task: &'static str, operation: &'static str) -> Call<'static> {
    Call {
        at: "2026-11-15T00:00:00Z",
        tool: "git",
        operation,
        args: r#"["fetch"]"#,
        task: Some(task),
        code: Some(0),
        outcome: "ok",
        stdout: "",
        stderr: "",
    }
}

/// The query of the rows of [`TASK`], with every row of the window.
fn task_query() -> CallQuery {
    CallQuery {
        task: Some(TASK.parse().unwrap()),
        run: None,
        since: None,
        until: None,
        window: CallWindow::All,
    }
}

/// The operations of `rows`, in their order.
fn operations(rows: &[CallRow]) -> Vec<String> {
    rows.iter().map(|row| row.operation.clone()).collect()
}

#[test]
fn next_page_reads_the_rows_after_the_cursor_in_pages() {
    let (_dir, path) = history();
    insert(&path, &[call_of(TASK, "a"), call_of(TASK, "b"), call_of(TASK, "c")]);
    let reader = Reader::open(&path).unwrap();
    let query = task_query();
    let mut cursor = 0;
    let first = next_page(&reader, &query, &mut cursor, 2).unwrap();
    assert_eq!((operations(&first), cursor), (vec!["a".to_owned(), "b".to_owned()], 2));
    let second = next_page(&reader, &query, &mut cursor, 2).unwrap();
    assert_eq!((operations(&second), cursor), (vec!["c".to_owned()], 3));
    let third = next_page(&reader, &query, &mut cursor, 2).unwrap();
    assert_eq!((operations(&third), cursor), (Vec::<String>::new(), 3));
}

#[test]
fn follow_prints_only_the_rows_recorded_after_the_first_read() {
    let (_dir, path) = history();
    insert(&path, &[call_of(TASK, "old")]);
    let reader = Reader::open(&path).unwrap();
    let query = task_query();
    let mut cursor = 0;
    let initial = next_page(&reader, &query, &mut cursor, 1000).unwrap();
    assert_eq!(operations(&initial), ["old"]);
    let idle = next_page(&reader, &query, &mut cursor, 1000).unwrap();
    assert_eq!(idle.len(), 0);
    insert(&path, &[call_of(TASK, "new")]);
    let followed = next_page(&reader, &query, &mut cursor, 1000).unwrap();
    assert_eq!(operations(&followed), ["new"]);
}

#[test]
fn follow_of_an_empty_result_starts_after_the_newest_row_of_the_history() {
    let (_dir, path) = history();
    insert(&path, &[call_of(OTHER_TASK, "other")]);
    let reader = Reader::open(&path).unwrap();
    let query = task_query();
    let mut cursor = 0;
    assert_eq!(next_page(&reader, &query, &mut cursor, 1000).unwrap().len(), 0);
    assert_eq!(cursor, 0);
    cursor = newest_id(&reader).unwrap();
    assert_eq!(cursor, 1);
    insert(&path, &[call_of(TASK, "new")]);
    let followed = next_page(&reader, &query, &mut cursor, 1000).unwrap();
    assert_eq!(operations(&followed), ["new"]);
}

/// A writer that keeps what it is given, inserts one more call into the history after its first flush, and fails
/// on its second flush, which ends a follow.
struct FollowWriter {
    /// Everything written so far.
    text: Vec<u8>,
    /// How many times the output was flushed.
    flushes: u32,
    /// The history that receives the call recorded during the follow.
    history: PathBuf,
}

impl std::io::Write for FollowWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.text.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flushes += 1;
        match self.flushes {
            1 => {
                insert(&self.history, &[call_of(TASK, "new")]);
                Ok(())
            }
            _ => Err(std::io::Error::other("follow ends in the test")),
        }
    }
}

#[test]
fn follow_starts_after_the_last_printed_call_and_prints_each_call_once() {
    let (_dir, path) = history();
    insert(&path, &[call_of(TASK, "old")]);
    let mut out = FollowWriter {
        text: Vec::new(),
        flushes: 0,
        history: path.clone(),
    };
    let result = print(
        &path,
        &task_query(),
        Follow::Keep,
        CallFormat::Lines,
        Zone::Utc,
        &mut out,
    );
    assert!(matches!(result, Err(super::LogError::Output(_))));
    let text = String::from_utf8(out.text).unwrap();
    let printed: Vec<&str> = text.lines().filter(|line| line.contains("git")).collect();
    assert_eq!(printed.len(), 2, "{text}");
    assert!(
        printed[0].contains("  old  ") && printed[1].contains("  new  "),
        "{text}"
    );
}
