//! Which review a report answers, when the items of one pull request stand at different fix passes.
use agent_core::state::{PullRequest, Timestamp};

use super::*;

/// A pull request of the fixture's shape.
fn pull_request() -> PullRequest {
    serde_json::from_value(serde_json::json!({
        "number": 82,
        "branch": "agents/codex-1/item-1-3",
        "opened_at": "2026-11-11T19:40:00Z"
    }))
    .unwrap()
}

#[test]
fn a_report_is_recorded_in_the_pass_of_the_most_fixed_item_when_the_joined_item_comes_first() {
    let requested_at: Timestamp = "2026-11-18T19:31:00Z".parse().unwrap();
    let offered = |item: &str, pass| Offered {
        requested_at,
        item: item.parse().unwrap(),
        pr: pull_request(),
        reviewer: "inv-kimi".parse().unwrap(),
        pass,
    };

    let asked = answer_among(
        vec![offered("2.1", 0), offered("1.3", 1)],
        "2026-11-18T19:32:00Z".parse().unwrap(),
    )
    .unwrap();

    assert_eq!(asked.passes, 1);
    assert_eq!(
        asked.items,
        vec!["2.1".parse::<ItemId>().unwrap(), "1.3".parse().unwrap()]
    );
}

use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, investigator, member, pr, review, run, solo_state, task, team_id};
use agent_core::state::{Findings, NewRun, RunEnd, State};
use agent_core::status::{RunOutcome, TaskStatus};
use std::path::Path;
use std::sync::Arc;

/// A reduced copy of the evidence: the same numbered findings, but explanation 28 exists in only the first item.
fn evidence_state() -> State {
    let ledgers: Vec<Findings> = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/review-evidence-ledgers.json"
    ))
    .unwrap();
    let mut state = solo_state();
    state
        .add_reviewer(&team_id(0), member(3, investigator("inv-1")))
        .unwrap();
    state
        .add_reviewer(&team_id(0), member(4, investigator("inv-2")))
        .unwrap();
    let mut team = state.team_mut(&team_id(0)).unwrap();
    for (index, (id, ledger)) in ["1.1", "1.2"].into_iter().zip(ledgers).enumerate() {
        let id = id.parse().unwrap();
        team.open_round(
            format!("round-20261111-15300{index}-test").parse().unwrap(),
            Some(id),
            at(1),
        )
        .unwrap();
        team.advance_item(
            id,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: pr(1).branch,
            },
        )
        .unwrap();
        team.advance_item(
            id,
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![review("inv-1", 3), review("inv-2", 4)],
            },
        )
        .unwrap();
        let mut item = team.item_mut(id).unwrap();
        item.start_findings();
        *item.findings_mut().unwrap() = ledger;
    }
    team.begin_run(
        &task(3),
        NewRun {
            id: run(3),
            at: at(21),
            session: None,
            rounds: vec![],
        },
    )
    .unwrap();
    let (_, mut reviewer) = team.find_mut(&task(3)).unwrap();
    reviewer.transition(TaskStatus::Running).unwrap();
    reviewer
        .end_run(
            at(22),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    reviewer.transition(TaskStatus::Waiting).unwrap();
    state
}

/// The evidence's open answers, retaining its refused answer on line 19 and invented evidence text.
fn evidence_report() -> String {
    let state = evidence_state();
    let ledger = state.team(&team_id(0)).unwrap().items()[0].findings().unwrap();
    let mut lines = vec!["VERDICT: REQUEST_CHANGES".to_owned()];
    for entry in ledger
        .entries()
        .iter()
        .filter(|entry| entry.status == agent_core::state::FindingStatus::Open)
    {
        if entry.number.get() != 28 {
            lines.push(format!("FINDING {}: OPEN — regression remains", entry.number));
        }
    }
    while lines.len() < 18 {
        lines.push(String::new());
    }
    lines.push("FINDING 28: ACCEPTED — the helper change is required to compile".to_owned());
    lines.push("STATUS: DONE".to_owned());
    lines.join("\n")
}

async fn pulls(owner: &Owner) -> Pulls {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    Pulls {
        texts: Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        checks: Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        settings: agent_runtime::github::GitHubSettings::default(),
        token: agent_core::config::Secret::try_from("invented-test-token".to_owned()).unwrap(),
        trusted: vec![],
    }
}

#[tokio::test]
async fn evidence_report_is_bounced_for_the_second_item_without_recording_either_item() {
    let state = evidence_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls(&owner).await);
    let located = owner.locate(&task(3)).unwrap();
    let before = state.team(&team_id(0)).unwrap().items().to_vec();

    let result = owner.review_ended(&task(3), &located, Some(&evidence_report())).await;

    assert!(matches!(result, Ok(())), "{result:?}");
    assert_eq!(owner.parts.state.team(&team_id(0)).unwrap().items(), before);
    assert_eq!(owner.watch.bounces.get(&task(3)), Some(&1));
    assert!(matches!(owner.reasons.get(&task(3)), Some(Why::ReviewFormat(_))));
    assert_eq!(
        owner.parts.state.find_task(&task(3)).unwrap().member.status(),
        TaskStatus::Queued
    );
}

#[tokio::test]
async fn recording_refusal_is_bounced_even_when_the_caller_bypasses_validation() {
    let state = evidence_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let pulls = pulls(&owner).await;
    let located = owner.locate(&task(3)).unwrap();
    let asked = owner.answered_by(&team_id(0), &task(3), at(21)).unwrap();
    let before = state.team(&team_id(0)).unwrap().items().to_vec();

    let result = owner
        .take_verdict(
            &pulls,
            &task(3),
            &located,
            &asked,
            ReviewVerdict::RequestChanges,
            &evidence_report(),
        )
        .await;

    assert!(matches!(result, Ok(())), "{result:?}");
    assert_eq!(owner.parts.state.team(&team_id(0)).unwrap().items(), before);
    assert_eq!(owner.watch.bounces.get(&task(3)), Some(&1));
}

/// Renders the actual prompt sent when the bounced reviewer is resumed.
async fn correction(owner: &Owner, pulls: &Pulls) -> String {
    let ctx = crate::daemon::owner::start::Context {
        state: &owner.parts.state,
        settings: &owner.parts.settings,
        texts: &owner.parts.texts,
        team_texts: &owner.parts.team_texts,
        question_texts: &owner.parts.question_texts,
        rules: &owner.parts.rules,
        home: owner.parts.store.home(),
        clock: &owner.parts.clock,
        why: owner.reasons.get(&task(3)),
        autopilot: Some(&pulls.texts),
        checks: Some(&pulls.checks),
    };
    let found = owner.parts.state.find_task(&task(3)).unwrap();
    let addition =
        super::super::prompts::sections_for(&ctx, &pulls.texts, &found, owner.parts.store.home().root(), ctx.why)
            .await
            .unwrap()
            .unwrap();
    let super::super::prompts::Addition::Replace(text) = addition else {
        panic!("a refused report must replace the resumed prompt");
    };
    text
}

#[tokio::test]
async fn correction_quotes_the_refused_line_and_the_second_items_allowed_answers() {
    let daemon = Daemon::new(&evidence_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let pulls = pulls(&owner).await;
    owner.pulls = Some(pulls.clone());
    let located = owner.locate(&task(3)).unwrap();
    owner
        .review_ended(&task(3), &located, Some(&evidence_report()))
        .await
        .unwrap();

    let text = correction(&owner, &pulls).await;

    assert!(text.contains("line 19"), "{text}");
    assert!(
        text.contains("FINDING 28: ACCEPTED — the helper change is required to compile"),
        "{text}"
    );
    assert!(text.contains("FINDING 28: RESOLVED"), "{text}");
    assert!(text.contains("FINDING 28: RESOLVED or OPEN — why"), "{text}");
    assert!(!text.contains("FINDING 28: ACCEPTED — why"), "{text}");
}

#[tokio::test]
async fn exhausting_report_bounces_asks_the_human_once_without_changing_items() {
    let state = evidence_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls(&owner).await);
    let (sender, mut notices) = tokio::sync::mpsc::channel(4);
    owner.parts.notices = sender;
    let located = owner.locate(&task(3)).unwrap();
    let before = state.team(&team_id(0)).unwrap().items().to_vec();
    for _ in 0..=MAX_VERDICT_BOUNCES {
        owner
            .review_ended(&task(3), &located, Some(&evidence_report()))
            .await
            .unwrap();
    }
    assert_eq!(owner.watch.bounces.get(&task(3)), Some(&3));
    assert!(
        owner
            .watch
            .announced
            .contains(&Announcement::NoVerdict { task: task(3) })
    );
    assert_eq!(owner.parts.state.team(&team_id(0)).unwrap().items(), before);
    let notice = notices.try_recv().unwrap();
    assert!(
        notice.notification.body().contains("FINDING 28: RESOLVED"),
        "{:?}",
        notice.notification
    );
    assert!(matches!(
        notices.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    owner
        .review_ended(&task(3), &located, Some(&evidence_report()))
        .await
        .unwrap();
    assert!(matches!(
        notices.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn a_valid_multi_item_report_records_the_same_answers_in_both_items() {
    let mut state = evidence_state();
    let ledger = state.team(&team_id(0)).unwrap().items()[0].findings().unwrap().clone();
    *state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.2".parse().unwrap())
        .unwrap()
        .findings_mut()
        .unwrap() = ledger.clone();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls(&owner).await);
    let located = owner.locate(&task(3)).unwrap();
    let message = evidence_report();
    let expected = ledger.parse_report(&message, ReviewVerdict::RequestChanges).unwrap();

    owner.review_ended(&task(3), &located, Some(&message)).await.unwrap();

    for item in owner.parts.state.team(&team_id(0)).unwrap().items() {
        let ItemPhase::InReview { reviews, .. } = item.phase() else {
            panic!("one reviewer remains");
        };
        assert!(matches!(
            reviews[0].outcome,
            ReviewOutcome::Submitted {
                verdict: ReviewVerdict::RequestChanges,
                ..
            }
        ));
        let stored = serde_json::to_value(item.findings().unwrap()).unwrap();
        assert_eq!(
            stored["pending"][task(3).as_str()],
            serde_json::to_value(&expected).unwrap()
        );
    }
    assert_eq!(owner.watch.bounces.get(&task(3)), None);
}

#[tokio::test]
async fn per_item_fix_uses_holders_task_and_exact_pr_branch_while_integration_uses_lead() {
    use agent_core::config::PublicationMode::{Integration, PerItem};
    for mode in [Integration, PerItem] {
        let fixture = crate::fixtures::team_state();
        let mut team = fixture.team(&team_id(0)).unwrap().clone();
        team.record_publication(mode);
        let item: ItemId = "1.1".parse().unwrap();
        let mut opened = pr(1);
        // A task remains the holder even when a takeover changes its agent name.
        opened.branch = format!("agents/previous-agent/{}-1.1", task(2)).parse().unwrap();
        team.open_round("round-20261111-153001-test".parse().unwrap(), Some(item), at(1))
            .unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: opened.branch.clone(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: opened.clone(),
                reviews: vec![],
            },
        )
        .unwrap();
        let mut state = State::new();
        state.insert_team(team).unwrap();
        let daemon = Daemon::new(&state, None);
        let (owner, _sinks) = daemon.bare_owner().await;
        assert_eq!(
            owner.fix_assignment(&team_id(0), item, &opened).unwrap(),
            Some((
                if mode == PerItem { "claude-1" } else { "inv-opus" }.parse().unwrap(),
                opened.branch.clone(),
            )),
            "{mode:?}"
        );
    }
}

/// Decision fields observed synchronously without installing a global subscriber.
#[derive(Clone, Default)]
struct PublicationDecisions(Arc<std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PublicationDecisions {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The fields of one decision event.
        #[derive(Default)]
        struct Fields(std::collections::BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.0.get("event").map(String::as_str) == Some("decision_taken") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

#[tokio::test]
async fn per_item_dispatch_and_fix_decisions_explain_holder_and_merge_policy() {
    use agent_core::config::PublicationMode::{Integration, PerItem};
    use tracing_subscriber::layer::SubscriberExt;
    for mode in [Integration, PerItem] {
        let fixture = crate::fixtures::team_state();
        let mut team = fixture.team(&team_id(0)).unwrap().clone();
        team.record_publication(mode);
        let item: ItemId = "1.1".parse().unwrap();
        let mut opened = pr(1);
        opened.branch = format!("agents/claude-1/{}-1.1", task(2)).parse().unwrap();
        team.open_round("round-20261111-153001-test".parse().unwrap(), Some(item), at(1))
            .unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: opened.branch.clone(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: opened.clone(),
                reviews: vec![],
            },
        )
        .unwrap();
        let mut state = State::new();
        state.insert_team(team.clone()).unwrap();
        let daemon = Daemon::new(&state, None);
        let (owner, _sinks) = daemon.bare_owner().await;
        let records = PublicationDecisions::default();
        tracing::subscriber::with_default(tracing_subscriber::registry().with(records.clone()), || {
            assert_eq!(crate::daemon::team::assignable(&team).unwrap(), vec![]);
            let expected = if mode == PerItem { "claude-1" } else { "inv-opus" };
            assert_eq!(
                owner.fix_assignment(&team_id(0), item, &opened).unwrap(),
                Some((expected.parse().unwrap(), opened.branch.clone()))
            );
        });
        let records = records.0.lock().unwrap();
        if mode == PerItem {
            let names: Vec<_> = records.iter().map(|record| record["decision"].as_str()).collect();
            assert_eq!(names, ["after_verdict"]);
            let fix: String = serde_json::from_str(&records[0]["result"]).unwrap();
            assert!(fix.contains("per-item: fixes stay with the holder"), "{fix}");
        } else {
            assert_eq!(records.len(), 0);
        }
    }
}

// Rule: a per-item team logs its assignment decision with the reasons that explain it: a ready item that waits because
// its only member holds an open item says so, and an integration team logs no reason of the mode.
#[test]
fn per_item_assignment_waiting_for_a_holder_is_logged_with_its_reason() {
    use agent_core::config::PublicationMode::{Integration, PerItem};
    use agent_core::state::{Crew, MergeMode, TaskListText, Team};
    use tracing_subscriber::layer::SubscriberExt;
    const TWO_FEATURES: &str = "Brief.\n\n1. First\n[ ] 1.1 One\n    Do it.\n\n2. Second\n[ ] 2.1 Two\n    Do that.\n";
    for mode in [Integration, PerItem] {
        let crew = Crew::solo(crate::fixtures::member(1, crate::fixtures::normal("claude-1"))).unwrap();
        let mut team = Team::new(
            team_id(0),
            crate::fixtures::repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(TWO_FEATURES.to_owned()).unwrap(),
            crew,
        );
        team.record_publication(mode);
        let item: ItemId = "1.1".parse().unwrap();
        let mut opened = pr(1);
        opened.branch = format!("agents/claude-1/{}-1.1", task(1)).parse().unwrap();
        team.open_round("round-20261111-153001-test".parse().unwrap(), Some(item), at(1))
            .unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: opened.branch.clone(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: opened,
                reviews: vec![],
            },
        )
        .unwrap();
        let records = PublicationDecisions::default();
        let assigned = tracing::subscriber::with_default(tracing_subscriber::registry().with(records.clone()), || {
            crate::daemon::team::assignable(&team).unwrap()
        });
        let records = records.0.lock().unwrap();
        match mode {
            PerItem => {
                assert_eq!(assigned, vec![]);
                assert_eq!(records.len(), 1);
                assert_eq!(records[0]["decision"], "assignable");
                let result: String = serde_json::from_str(&records[0]["result"]).unwrap();
                assert!(result.contains("per-item: open items retain their holders"), "{result}");
                assert!(!result.contains("successors start only after"), "{result}");
            }
            Integration => {
                assert_eq!(assigned.len(), 1);
                let logged: String = records.iter().map(|record| record["result"].clone()).collect();
                assert!(!logged.contains("per-item"), "{logged}");
            }
        }
    }
}

/// The `assignable` results logged while `team` is asked what to assign, with what it assigns.
fn logged_assignment(team: &Team) -> (Vec<String>, usize) {
    use tracing_subscriber::layer::SubscriberExt;
    let records = PublicationDecisions::default();
    let assigned = tracing::subscriber::with_default(tracing_subscriber::registry().with(records.clone()), || {
        crate::daemon::team::assignable(team).unwrap()
    });
    let results = records
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|record| record["decision"] == "assignable")
        .map(|record| record["result"].clone())
        .collect();
    (results, assigned.len())
}

/// A team of one member, `claude-1`, with two parallel features, in `mode`; item 1.1 is in progress when `started`.
fn two_feature_team(mode: agent_core::config::PublicationMode, started: bool) -> Team {
    use agent_core::state::{Crew, MergeMode, TaskListText};
    const TWO_FEATURES: &str = "Brief.\n\n1. First\n[ ] 1.1 One\n    Do it.\n\n2. Second\n[ ] 2.1 Two\n    Do that.\n";
    let crew = Crew::solo(crate::fixtures::member(1, crate::fixtures::normal("claude-1"))).unwrap();
    let mut team = Team::new(
        team_id(0),
        crate::fixtures::repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(TWO_FEATURES.to_owned()).unwrap(),
        crew,
    );
    team.record_publication(mode);
    if started {
        let item: ItemId = "1.1".parse().unwrap();
        team.open_round("round-20261111-153001-test".parse().unwrap(), Some(item), at(1))
            .unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: format!("agents/claude-1/{}-1.1", task(1)).parse().unwrap(),
            },
        )
        .unwrap();
    }
    team
}

// Rule: an integration team that assigns nothing logs no assignment decision, also when a ready item waits for its
// busy member: only a per-item team logs its waits.
#[test]
fn an_integration_team_that_assigns_nothing_logs_no_decision_when_an_item_waits() {
    use agent_core::config::PublicationMode::{Integration, PerItem};
    for (mode, logged) in [(Integration, 0), (PerItem, 1)] {
        let (results, assigned) = logged_assignment(&two_feature_team(mode, true));
        assert_eq!(assigned, 0);
        assert_eq!(results.len(), logged, "{mode:?}: {results:?}");
    }
}

// Rule: a per-item team that assigns an item says that its successors start only after the merge of their predecessors;
// an integration team says nothing of the mode.
#[test]
fn a_per_item_assignment_is_logged_with_the_merge_reason_and_an_integration_one_without() {
    use agent_core::config::PublicationMode::{Integration, PerItem};
    let (per_item, assigned) = logged_assignment(&two_feature_team(PerItem, false));
    assert_eq!(assigned, 1);
    assert_eq!(per_item.len(), 1);
    assert!(
        per_item[0].contains("per-item: successors start only after the merge of their predecessors"),
        "{per_item:?}"
    );
    let (integration, assigned) = logged_assignment(&two_feature_team(Integration, false));
    assert_eq!(assigned, 1);
    assert_eq!(integration.len(), 1);
    assert!(!integration[0].contains("per-item"), "{integration:?}");
}
