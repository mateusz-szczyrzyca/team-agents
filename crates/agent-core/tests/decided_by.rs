//! Who decided a history row: old rows without a decider read as the human and keep their old JSON.

use std::num::NonZeroU32;

use agent_core::decide::control::DecidedBy;
use agent_core::history::HistoryEvent;
use agent_core::ids::TaskId;
use agent_core::protocol::{Client, ControlAction, Target};
use agent_core::state::AnsweredVia;
use serde_json::json;

/// A history payload written before decisions record who made them.
const BEFORE: &str = include_str!("fixtures/history-before-decided-by.json");

#[test]
fn a_history_row_without_decided_by_reads_as_the_human() {
    let events: Vec<HistoryEvent> = serde_json::from_str(BEFORE).unwrap();
    assert_eq!(events.len(), 2);
    let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    assert_eq!(
        events[0],
        HistoryEvent::QuestionAnswered {
            task: task.clone(),
            number: NonZeroU32::MIN,
            text: "## 1. Which?\n**Verdict:** ok".to_owned(),
            via: AnsweredVia::Command,
            by: None,
        }
    );
    assert_eq!(
        events[1],
        HistoryEvent::Controlled {
            action: ControlAction::Stop,
            target: Target::Task(task.clone()),
            by: Client::Cli,
            tasks: vec![task],
            decided_by: None,
        }
    );
    let by = |event: &HistoryEvent| match event {
        HistoryEvent::QuestionAnswered { by, .. } => by.clone().unwrap_or(DecidedBy::Human),
        HistoryEvent::Controlled { decided_by, .. } => decided_by.clone().unwrap_or(DecidedBy::Human),
        other => panic!("not a decision: {other:?}"),
    };
    assert_eq!(
        events.iter().map(by).collect::<Vec<_>>(),
        [DecidedBy::Human, DecidedBy::Human]
    );
    let saved = format!("{}\n", serde_json::to_string_pretty(&events).unwrap());
    assert_eq!(saved, BEFORE, "an old human row must save byte for byte as before");
}

#[test]
fn a_decided_row_saves_the_decider_that_was_recorded() {
    let task: TaskId = "task-20261224-070000-k3x9".parse().unwrap();
    let answered = HistoryEvent::QuestionAnswered {
        task: task.clone(),
        number: NonZeroU32::MIN,
        text: "## 1. Which?\n**Verdict:** ok".to_owned(),
        via: AnsweredVia::Command,
        by: Some(DecidedBy::Supervisor {
            name: "alpha".parse().unwrap(),
        }),
    };
    let value = serde_json::to_value(&answered).unwrap();
    assert_eq!(value["by"], json!({"kind": "supervisor", "name": "alpha"}));
    assert_eq!(serde_json::from_value::<HistoryEvent>(value).unwrap(), answered);

    let controlled = HistoryEvent::Controlled {
        action: ControlAction::Say,
        target: Target::Task(task.clone()),
        by: Client::Run { task: task.clone() },
        tasks: vec![task.clone()],
        decided_by: Some(DecidedBy::Run { task: task.clone() }),
    };
    let value = serde_json::to_value(&controlled).unwrap();
    assert_eq!(value["decided_by"], json!({"kind": "run", "task": task}));
    assert_eq!(serde_json::from_value::<HistoryEvent>(value).unwrap(), controlled);
}
