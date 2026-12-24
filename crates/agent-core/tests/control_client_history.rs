//! Run client identities stay credential-free in history and subscription events.

use agent_core::cli::ActivityEvent;
use agent_core::history::{ClientKind, Cut, EventRecord, HistoryEvent, Record, SequencedRecord, Step};
use agent_core::protocol::{Client, ControlAction, EventKind, Target};
use agent_core::story::{PromptView, Selection, StepView, StoryOptions, json_lines, render};
use serde_json::{Value, json};

/// A requesting task distinct from the task the control targets.
const CALLER: &str = "task-20261211-002632-a1b2";

/// The task named by the control.
const TARGET: &str = "task-20261211-002632-c3d4";

/// The team whose story receives the event.
const TEAM: &str = "team-20261211-002632-e5f6";

#[test]
fn run_clients_keep_the_existing_cli_activity_keyword() {
    let client: Client = serde_json::from_value(json!({"kind": "run", "task": CALLER})).unwrap();
    assert_eq!(ClientKind::of(&client), ClientKind::Cli);
    assert_eq!(ClientKind::of(&client).to_string(), "cli");
}

#[test]
fn run_client_tasks_are_history_identities_and_subscription_payloads() {
    let client: Client = serde_json::from_value(json!({"kind": "run", "task": CALLER})).unwrap();
    let event = HistoryEvent::Controlled {
        action: ControlAction::Stop,
        target: Target::Task(TARGET.parse().unwrap()),
        by: client.clone(),
        tasks: vec![TARGET.parse().unwrap()],
        decided_by: None,
    };
    assert_eq!(event.identities(), vec![TARGET, CALLER, TARGET]);
    let serialized = serde_json::to_value(&event).unwrap();
    assert_eq!(serialized["by"], json!({"kind": "run", "task": CALLER}));
    assert_eq!(serde_json::from_value::<HistoryEvent>(serialized).unwrap(), event);
    let subscription = EventKind::Controlled {
        team: TEAM.parse().unwrap(),
        task: Some(TARGET.parse().unwrap()),
        action: ControlAction::Stop,
        by: client,
    };
    let serialized = serde_json::to_value(&subscription).unwrap();
    assert_eq!(serialized["by"], json!({"kind": "run", "task": CALLER}));
    assert_eq!(serde_json::from_value::<EventKind>(serialized).unwrap(), subscription);
}

#[test]
fn stories_keep_run_identity_in_both_control_events_and_activity_steps() {
    let client: Client = serde_json::from_value(json!({"kind": "run", "task": CALLER})).unwrap();
    let at = "2026-12-11T00:26:32Z".parse().unwrap();
    let team: agent_core::ids::TeamId = TEAM.parse().unwrap();
    let records = [
        SequencedRecord {
            sequence: 1,
            at,
            team: team.clone(),
            rounds: Vec::new(),
            cut: Cut::default(),
            record: Record::Event(Box::new(EventRecord {
                at,
                team: team.clone(),
                rounds: Vec::new(),
                event: HistoryEvent::Controlled {
                    action: ControlAction::Stop,
                    target: Target::Task(TARGET.parse().unwrap()),
                    by: client.clone(),
                    tasks: vec![TARGET.parse().unwrap()],
                    decided_by: None,
                },
            })),
        },
        SequencedRecord {
            sequence: 2,
            at,
            team: team.clone(),
            rounds: Vec::new(),
            cut: Cut::default(),
            record: Record::Step(Box::new(Step {
                run: "run-20261211-002632-a1b2".parse().unwrap(),
                number: 1.try_into().unwrap(),
                at,
                event: ActivityEvent::Control {
                    action: ControlAction::Stop,
                    by: client,
                },
            })),
        },
    ];
    let selection = Selection::Team(team);
    let lines = json_lines(&records, &selection);
    assert_eq!(lines.len(), 2);
    let event: Value = serde_json::from_str(&lines[0]).unwrap();
    let step: Value = serde_json::from_str(&lines[1]).unwrap();
    assert_eq!(event["record"]["by"], json!({"kind": "run", "task": CALLER}));
    assert_eq!(step["record"]["event"]["by"], json!({"kind": "run", "task": CALLER}));
    let text = render(
        &records,
        &selection,
        StoryOptions {
            prompts: PromptView::Preview,
            steps: StepView::Listed,
        },
    );
    assert!(text.contains(&format!("from a run of {CALLER}")));
}
