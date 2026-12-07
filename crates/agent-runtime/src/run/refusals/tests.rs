//! The unit tests of [`super::record_refused_merges`]: one note line becomes one `commit_refused_foreign_merge`
//! record with the four pieces of the refusal, and a line that holds no refusal is a warning of its own.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use agent_core::ids::{RunId, TaskId};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt};

use super::record_refused_merges;
use crate::store::Home;

/// The task whose run directory the note lives in.
const TASK: &str = "task-20261121-190924-k3x9";

/// The run the refusals belong to.
const RUN: &str = "run-20261112-100001-r1r1";

/// The commit the refused merge brought in: 40 hex digits, as a commit ID must be.
const MERGED: &str = "9b74c9897bac770ffc0291ae2a54e4838f8c5459";

/// The base branch of the task's repository, the only one a run may merge.
const BASE: &str = "main";

/// The fields of one log event, with `event` among them.
#[derive(Debug, Clone, Default)]
struct Logged {
    /// The field names as they were recorded, with their values as text.
    fields: BTreeMap<String, String>,
}

impl Logged {
    /// The event's name, empty when the record carries none.
    fn event(&self) -> &str {
        self.fields.get("event").map_or("", String::as_str)
    }
}

impl Visit for Logged {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields.insert(
            field.name().to_owned(),
            format!("{value:?}").trim_matches('"').to_owned(),
        );
    }
}

/// Collects the events logged while a future runs under it: the recorder of the tests that watch a run's tracing,
/// taken from `crates/agent/tests/guard_bypass_process.rs`.
#[derive(Debug, Clone, Default)]
struct Recorder {
    /// Every event the layer has seen, in order.
    events: Arc<Mutex<Vec<Logged>>>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Recorder {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut logged = Logged::default();
        event.record(&mut logged);
        self.events.lock().unwrap().push(logged);
    }
}

/// The events `record_refused_merges` logs for a temporary home whose run directory holds `note`; the home is gone
/// when the future's own recording of it is over.
async fn logged(note: Option<&str>) -> Vec<Logged> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home_path = root.join("home");
    std::fs::create_dir_all(&home_path).unwrap();
    let absolute = home_path.to_str().unwrap().parse().unwrap();
    let home = Home::new(&absolute);
    let task = TaskId::from_str(TASK).unwrap();
    let run = RunId::from_str(RUN).unwrap();
    if let Some(text) = note {
        let path = home.commit_refused_foreign_merge_file(&task, &run);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
    }
    let recorder = Recorder::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(recorder.clone()));
    tracing::instrument::WithSubscriber::with_subscriber(record_refused_merges(&home, &task, &run), dispatch).await;
    recorder.events.lock().unwrap().clone()
}

/// Worker-file notes use the same end-of-run logging boundary as foreign merges.
async fn logged_worker_step(note: Option<&str>, unreadable: bool) -> Vec<Logged> {
    let tmp = tempfile::tempdir().unwrap();
    let home = Home::new(&tmp.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = TASK.parse().unwrap();
    let run: RunId = RUN.parse().unwrap();
    let path = home.run_dir(&task, &run).join("commit-refused-worker-step.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    if let Some(note) = note {
        std::fs::write(&path, note).unwrap();
    }
    if unreadable {
        std::fs::create_dir(&path).unwrap();
    }
    let recorder = Recorder::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(recorder.clone()));
    tracing::instrument::WithSubscriber::with_subscriber(
        super::record_refused_worker_steps(&home, &task, &run),
        dispatch,
    )
    .await;
    recorder.events.lock().unwrap().clone()
}

#[tokio::test]
async fn worker_step_refusal_note_logs_context_and_reports_damaged_notes() {
    let events = logged_worker_step(
        Some("{\"step\":\"1.1\",\"request\":42,\"path\":\"src/café.rs\"}\n"),
        false,
    )
    .await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event(), "commit_refused_worker_step");
    for (field, value) in [
        ("task", TASK),
        ("run", RUN),
        ("step", "1.1"),
        ("request", "H42"),
        ("path", "src/café.rs"),
    ] {
        assert_eq!(events[0].fields.get(field).map(String::as_str), Some(value));
    }
    assert_eq!(logged_worker_step(None, false).await.len(), 0);
    for events in [
        logged_worker_step(Some("broken\n"), false).await,
        logged_worker_step(None, true).await,
    ] {
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event(), "git_call_failed");
    }
}

/// One refusal, one event of its own with everything the reader of the log needs: which run refused, which commit it
/// would have merged in, and which base may be merged instead.
#[tokio::test]
async fn one_line_of_a_note_becomes_one_commit_refused_foreign_merge_event() {
    let events = logged(Some(&format!("{MERGED} {BASE}\n"))).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.event(), "commit_refused_foreign_merge");
    assert_eq!(event.fields.get("task").map(String::as_str), Some(TASK));
    assert_eq!(event.fields.get("run").map(String::as_str), Some(RUN));
    assert_eq!(event.fields.get("merged").map(String::as_str), Some(MERGED));
    assert_eq!(event.fields.get("base").map(String::as_str), Some(BASE));
}

/// A run that refused nothing has no note, and its end logs nothing extra: the usual case costs no record among
/// the run's own.
#[tokio::test]
async fn a_run_without_a_note_logs_nothing() {
    let events = logged(None).await;
    assert!(events.is_empty(), "{events:?}");
}

/// A file that holds no refusal cannot be told apart from a note a stranger wrote: nothing is logged as a refusal,
/// and the run's files get their warning with `git_call_failed`, so the line is not dropped unnoticed.
#[tokio::test]
async fn a_note_line_that_holds_no_refusal_is_logged_as_git_call_failed() {
    let events = logged(Some(&format!("not a commit {BASE}\n"))).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.event(), "git_call_failed");
    assert_eq!(event.fields.get("task").map(String::as_str), Some(TASK));
    assert_eq!(event.fields.get("run").map(String::as_str), Some(RUN));
}
