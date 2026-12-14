//! A `SPLIT:` line the harness cannot take is recorded with its reason, and its author is told and woken for it.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::history::Record;
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

fn proposal() -> serde_json::Value {
    serde_json::json!({"parent":"1.1", "scope":{"kind":"unchanged"}, "parts":[
        {"title":"First", "delivers":"Independent first deliverable", "checks":"Read first",
         "depends_on":[], "estimate":{"amount":100,"unit":"lines"}},
        {"title":"Second", "delivers":"Independent second deliverable", "checks":"Read second",
         "depends_on":["a"], "estimate":{"amount":100,"unit":"lines"}}
    ]})
}

// Rule: a coordinator that ends a run with `SPLIT: 1.1` for an item that is split already is not left to wait: the refusal
// is recorded in the log and the history with its reason, the coordinator is told in a message of the catalog that says
// what to do instead, and it is woken for it, with no question to the human.
#[tokio::test]
async fn a_second_split_of_an_item_is_refused_recorded_and_told_to_its_author() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "proposal:good,proposal:good,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let dir = rig.home.root().join("fake-proposals");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.json"), proposal().to_string()).unwrap();
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("\n[log]\nlevel = \"debug\"\n");
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    // The third run of the coordinator exists only because the second was woken, with the reason in the bus.
    rig.prompt(&tasks[0], 3).await;
    rig.stop().await.unwrap();

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let events: Vec<_> = reader
        .team_records(&id)
        .unwrap()
        .into_iter()
        .filter_map(|row| match row.record {
            Record::Event(event) if event.event.kind().to_string() == "split_decision" => {
                Some(serde_json::to_value(event.event).unwrap())
            }
            _ => None,
        })
        .collect();
    let outcomes: Vec<_> = events.iter().map(|event| event["decision"].as_str().unwrap()).collect();
    assert_eq!(outcomes, vec!["approved", "corrected"], "{events:?}");
    assert!(
        events[1]["reason"].as_str().unwrap().contains("already split"),
        "{events:?}"
    );
    let logs = reader.daemon_logs().unwrap();
    let decisions = logs
        .iter()
        .filter(|row| {
            row.event().as_str() == "decision_taken"
                && row.fields().get("decision") == Some(&serde_json::json!("split_proposal"))
        })
        .count();
    assert_eq!(decisions, 2);
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("Item 1.1 is already split"), "{messages}");
    assert!(!rig.home.questions_file(&tasks[0], std::num::NonZeroU32::MIN).exists());
}

/// A team whose coordinator runs `script`, with the proposal `good` in the home and the debug log on.
async fn team_with(script: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", script),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let dir = rig.home.root().join("fake-proposals");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.json"), proposal().to_string()).unwrap();
    rig
}

fn messages(rig: &Rig) -> String {
    std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default()
}

// Rule: a name that is no item of the team is refused by name, and its author is told and woken.
#[tokio::test]
async fn a_split_of_an_item_the_team_does_not_have_is_refused_by_name_and_told() {
    let mut rig = team_with("split-line:9.9@SLEEPING,sleep").await;
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(
        messages(&rig).contains("The team has no item named `9.9`"),
        "{}",
        messages(&rig)
    );
    assert!(!rig.home.questions_file(&tasks[0], std::num::NonZeroU32::MIN).exists());
}

// Rule: the refusal is told and the run's own STATUS: is acted on: QUESTIONS puts the question to the human, as it does
// when no split is refused.
#[tokio::test]
async fn a_refusal_does_not_throw_away_the_status_questions() {
    use agent_core::status::TaskStatus;
    let mut rig = team_with("proposal:good,split-line:1.1@QUESTIONS").await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    let state = rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();

    assert_eq!(
        state.team(&id).unwrap().crew().coordinator().unwrap().questions().len(),
        1
    );
    assert!(
        messages(&rig).contains("Item 1.1 is already split"),
        "{}",
        messages(&rig)
    );
}

// Rule: a refused line followed by STATUS: DONE ends the run as DONE does: the coordinator is told, and its task is not
// failed or lost.
#[tokio::test]
async fn a_refusal_does_not_throw_away_the_status_done() {
    use agent_core::state::{RunEnd, RunState};
    use agent_core::status::RunOutcome;
    let mut rig = team_with("proposal:good,split-line:1.1@DONE,sleep").await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.prompt(&tasks[0], 2).await;
    let state = rig
        .state_where("the run that ended with DONE is recorded", |state| {
            state
                .team(&id)
                .and_then(|team| team.find(&tasks[0]).map(|(_, member)| member.runs().to_vec()))
                .is_some_and(|runs| {
                    runs.get(1).is_some_and(|run| {
                        matches!(
                            run.state(),
                            RunState::Ended {
                                end: RunEnd::Reported {
                                    outcome: RunOutcome::Done
                                },
                                ..
                            }
                        )
                    })
                })
        })
        .await;
    rig.stop().await.unwrap();

    assert!(state.team(&id).is_some());
    assert!(
        messages(&rig).contains("Item 1.1 is already split"),
        "{}",
        messages(&rig)
    );
}

// Rule: a coordinator that repeats a refused line is told as many times as a proposal is corrected (`[split] corrections`,
// two) and then its own STATUS: is acted on: it is not run again forever.
#[tokio::test]
async fn a_coordinator_that_repeats_a_refused_line_is_told_twice_and_then_left_to_its_status() {
    use agent_core::status::TaskStatus;
    let mut rig =
        team_with("proposal:good,split-line:1.1@SLEEPING,split-line:1.1@SLEEPING,split-line:1.1@SLEEPING,sleep").await;
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.prompt(&tasks[0], 4).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let told = messages(&rig)
        .lines()
        .filter(|line| line.contains("Item 1.1 is already split"))
        .count();
    let runs = rig.runs(&tasks[0]);
    rig.stop().await.unwrap();

    assert_eq!(told, 2, "{}", messages(&rig));
    assert_eq!(runs, 4);
}

// Rule: every refusal is in the log at the default level, with a log event, and in the history with its reason: also the
// refusal of a number the team does not have.
#[tokio::test]
async fn every_refusal_is_in_the_log_and_the_history_with_its_reason() {
    use agent_core::history::Record;
    use agent_runtime::history::Reader;
    let mut rig = team_with("split-line:9.9@SLEEPING,sleep").await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;
    rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logged: Vec<_> = reader
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event().as_str() == "request_refused" && row.fields().contains_key("reason"))
        .collect();
    let events: Vec<_> = reader
        .team_records(&id)
        .unwrap()
        .into_iter()
        .filter_map(|row| match row.record {
            Record::Event(event) if event.event.kind().to_string() == "split_decision" => {
                Some(serde_json::to_value(event.event).unwrap())
            }
            _ => None,
        })
        .collect();

    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(
        logged[0].fields()["reason"]
            .as_str()
            .unwrap()
            .contains("no item named `9.9`"),
        "{logged:?}"
    );
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["decision"], "corrected");
    assert_eq!(events[0]["item"], "9.9");
    assert!(
        events[0]["reason"].as_str().unwrap().contains("no item named `9.9`"),
        "{events:?}"
    );
}

// Rule: with `[split] corrections = 0` the author of a refused line is still told once, and then left to its status.
#[tokio::test]
async fn with_no_corrections_the_author_of_a_refused_line_is_told_once() {
    use agent_core::status::TaskStatus;
    let mut rig = team_with("proposal:good,split-line:1.1@SLEEPING,split-line:1.1@SLEEPING,sleep").await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("\n[split]\ncorrections = 0\n");
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.prompt(&tasks[0], 3).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let told = messages(&rig)
        .lines()
        .filter(|line| line.contains("Item 1.1 is already split"))
        .count();
    let runs = rig.runs(&tasks[0]);
    rig.stop().await.unwrap();

    assert_eq!(told, 1, "{}", messages(&rig));
    assert_eq!(runs, 3);
}

/// Makes only the daemon's first send fail, preserving the real bus for team creation and later runs.
fn refuse_first_send(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let real = crate::daemon::owner::fixture::agentbus_binary().display().to_string();
    let flaky = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/flaky-agentbus.sh");
    assert!(config.contains(&format!("agentbus = \"{real}\"")), "{config}");
    std::fs::write(
        rig.home.config_file(),
        config.replace(
            &format!("agentbus = \"{real}\""),
            &format!("agentbus = \"{}\"", flaky.display()),
        ),
    )
    .unwrap();
    std::fs::write(rig.home.root().join("real-agentbus"), &real).unwrap();
    std::fs::write(rig.home.root().join("flaky-bus-refuse-once"), "send").unwrap();
}

#[tokio::test]
async fn a_refused_split_whose_bus_send_fails_is_recorded_and_explained_in_the_next_prompt() {
    use agent_core::history::{HistoryEvent, SplitDecision};
    use agent_core::log::LogEvent;
    let mut rig = team_with("split-line:9.9@SLEEPING,sleep").await;
    refuse_first_send(&rig);
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;
    let prompt = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(!rig.home.root().join("flaky-bus-refuse-once").exists());
    assert!(!messages(&rig).contains("Your SPLIT: line was not taken"));
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    let refusal = logs.iter().find(|row| row.event() == LogEvent::RequestRefused).unwrap();
    assert_eq!(refusal.fields().get("item"), Some(&serde_json::json!("9.9")));
    assert_eq!(refusal.fields().get("refused"), Some(&serde_json::json!(1)));
    assert_eq!(refusal.fields().get("told"), Some(&serde_json::json!(true)));
    let reason = refusal.fields().get("reason").unwrap().as_str().unwrap();
    let bus = logs.iter().find(|row| row.event() == LogEvent::BusDown).unwrap();
    assert_eq!(bus.task(), Some(&tasks[0]));
    assert_eq!(
        bus.fields().get("error"),
        Some(&serde_json::json!(
            "agentbus send failed with status 3 (NotFound): not found"
        ))
    );
    let events: Vec<_> = reader
        .team_records(&id)
        .unwrap()
        .into_iter()
        .filter_map(|row| match row.record {
            Record::Event(event) if matches!(event.event, HistoryEvent::SplitDecision { .. }) => Some(event.event),
            _ => None,
        })
        .collect();
    assert_eq!(
        events,
        vec![HistoryEvent::SplitDecision {
            task: tasks[0].clone(),
            item: "9.9".parse().unwrap(),
            decision: SplitDecision::Corrected,
            corrections: 1,
            question: None,
            reason: reason.to_owned(),
        }]
    );
    assert!(prompt.contains("Your SPLIT: line was not taken"), "{prompt}");
    assert!(prompt.contains(reason), "{prompt}");
}

// Rule (#840): a coordinator that ends with `SPLIT: 1.1` while item 1.1 is `Fixing` in its open round is told that the
// item has its pull request open (and not that it has no open round), and no split plan is recorded.
#[tokio::test]
async fn a_split_of_an_item_in_fixing_is_refused_with_open_pull_request_reason() {
    use agent_core::state::ItemPhase;

    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "work,split-line:1.1@SLEEPING,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "review-reasons"),
            investigator("inv-r2", "review-reasons"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    // The third run of the coordinator exists only because the refusal of its second run woke it.
    rig.prompt(&tasks[0], 3).await;
    let state = rig.state();
    rig.stop().await.unwrap();

    let team = state.team(&id).unwrap();
    let item: agent_core::ids::ItemId = "1.1".parse().unwrap();
    assert!(matches!(team.item(item).unwrap().phase(), ItemPhase::Fixing { .. }));
    assert!(team.split_proposal(item).is_none(), "no proposal is saved");
    assert!(team.splits().is_empty(), "no split plan is recorded");
    let bus_messages = messages(&rig);
    assert!(
        bus_messages.contains("has its pull request open"),
        "expected open-PR refusal message:\n{bus_messages}"
    );
    assert!(
        !bus_messages.contains("has no open round"),
        "must not claim the item has no open round:\n{bus_messages}"
    );
}
