//! Tests that daemon idle transitions record [`IdleCause`] on the member and in `task_status_changed` logs (R8).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
use agent_core::state::{IdleCause, NewRun, RunEnd};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::run::{FinishedRun, Progress};
use tracing_subscriber::layer::SubscriberExt;

use super::fixture::{Daemon, pair_state, reviewed_pair_state};
use crate::fixtures::{at, run, task};

#[derive(Clone, Default)]
struct LogEvents(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);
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
        self.0.lock().unwrap().push(fields.0);
    }
}

impl LogEvents {
    fn named(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.get("event").map(String::as_str) == Some(name))
            .cloned()
            .collect()
    }
}

#[tokio::test]
async fn sleeping_run_sets_idle_sleeping_and_logs_cause() {
    let mut state = pair_state();
    state
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Sleeping,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: SLEEPING".to_owned()),
            },
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.idle(), Some(IdleCause::Sleeping));

    let waiting_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("waiting"))
        .expect("task_status_changed row to waiting");
    assert_eq!(waiting_row.get("cause").map(String::as_str), Some("sleeping"));
}

#[tokio::test]
async fn reviewer_between_reviews_sets_idle_next_review() {
    let mut state = reviewed_pair_state();
    state
        .begin_run(
            &task(3),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner
        .finished(
            &task(3),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.idle(), Some(IdleCause::NextReview));

    let waiting_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("waiting"))
        .expect("task_status_changed row to waiting");
    assert_eq!(waiting_row.get("cause").map(String::as_str), Some("next_review"));
}

#[tokio::test]
async fn move_maybe_idle_with_none_clears_stale_cause_on_waiting_to_stopped() {
    let mut state = reviewed_pair_state();
    {
        let (_, mut member) = state.find_task_mut(&task(3)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.set_idle(Some(IdleCause::NextReview));
        member.transition(TaskStatus::Waiting).unwrap();
    }

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    let team_id = owner.locate(&task(3)).unwrap().team;
    let mut protocol_events = Vec::new();
    owner
        .move_maybe_idle(&task(3), &team_id, TaskStatus::Stopped, None, &mut protocol_events)
        .unwrap();

    let member = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), None);

    let stopped_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
        .expect("task_status_changed row to stopped");
    assert_eq!(stopped_row.get("cause"), None);
}

#[test]
fn idle_cause_for_finish_pause_halt_on_stopped_keeps_lead_takeover_cause() {
    use agent_core::kinds::Role;
    use agent_core::state::StopCause;

    use crate::daemon::control::Halt;

    let hung_while_paused = super::idle_cause_for_finish(
        TaskStatus::Stopped,
        Some(Halt::Pause),
        None,
        super::FinishStopKind::Hung,
        &RunEnd::Hung,
        Role::Member,
    );
    assert_eq!(hung_while_paused, Some(IdleCause::HungToLead));

    let failed_while_paused = super::idle_cause_for_finish(
        TaskStatus::Stopped,
        Some(Halt::Pause),
        None,
        super::FinishStopKind::Other,
        &RunEnd::Reported {
            outcome: RunOutcome::Failed,
        },
        Role::Member,
    );
    assert_eq!(failed_while_paused, Some(IdleCause::WorkToLead));

    let stopped_by_human = super::idle_cause_for_finish(
        TaskStatus::Stopped,
        Some(Halt::Stop),
        None,
        super::FinishStopKind::Hung,
        &RunEnd::Hung,
        Role::Member,
    );
    assert_eq!(stopped_by_human, Some(IdleCause::Stopped(StopCause::Human)));
}

fn silent_opinion_ledger() -> agent_core::state::Findings {
    use std::num::NonZeroU32;

    use agent_core::review_findings::{Finding, Severity};
    use agent_core::review_response::opinion::Evidence;
    use agent_core::state::{FindingStatus, Findings, OpinionFailure, OpinionRequest, RecordedFinding};

    let one = NonZeroU32::new(1).unwrap();
    let mut ledger = Findings::new(vec![RecordedFinding {
        number: one,
        finding: Finding {
            severity: Severity::Blocker,
            rule: "COR".to_owned(),
            place: "src/lib.rs:1".to_owned(),
            text: "broken".to_owned(),
            check: "check".to_owned(),
        },
        reporter: "inv-a".parse().unwrap(),
        pass: one,
        status: FindingStatus::Open,
    }])
    .unwrap();
    ledger
        .request_opinion(
            one,
            OpinionRequest {
                pass: one,
                head: "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
                reason: Evidence::try_from("disputed".to_owned()).unwrap(),
            },
        )
        .unwrap();
    for (inv, op_task, asked_at) in [
        ("inv-b", task(10), at(1)),
        ("inv-c", task(11), at(2)),
        ("inv-codex", task(3), at(3)),
    ] {
        ledger
            .assign_opinion_at(one, inv.parse().unwrap(), op_task.clone(), asked_at)
            .unwrap();
        ledger.fail_opinion(one, &op_task, OpinionFailure::Silent).unwrap();
    }
    ledger
}

fn exhausted_silent_opinion_state() -> agent_core::state::State {
    use std::num::NonZeroU32;

    use agent_core::state::{
        Crew, ItemPhase, Member, MergeMode, PrNumber, PullRequest, Review, ReviewOutcome, State, TaskListText, Team,
        TeamMembers,
    };
    use agent_core::status::ReviewVerdict;

    use crate::fixtures::{investigator, member, normal, repo, team_id};

    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let list = "One item.\n\n1. Work\n[ ] 1.1 Fix\n    Do it.\n";
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(list.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    state
        .add_reviewer(&team_id(0), member(3, investigator("inv-codex")))
        .unwrap();

    let item_id: agent_core::ids::ItemId = "1.1".parse().unwrap();
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::new(7).unwrap()),
        branch: "agents/claude-1/item-1.1".parse().unwrap(),
        opened_at: at(5),
    };
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round("round-20261111-153001-q1w2".parse().unwrap(), Some(item_id), at(4))
            .unwrap();
        let mut item = team.item_mut(item_id).unwrap();
        item.advance(ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: pr.branch.clone(),
        })
        .unwrap();
        item.advance(ItemPhase::InReview {
            pr: pr.clone(),
            reviews: vec![Review {
                reviewer: "inv-a".parse().unwrap(),
                task: task(9),
                requested_at: at(5),
                outcome: ReviewOutcome::Submitted {
                    verdict: ReviewVerdict::RequestChanges,
                    at: at(6),
                },
            }],
        })
        .unwrap();
        item.advance(ItemPhase::Fixing {
            assignee: "claude-1".parse().unwrap(),
            branch: pr.branch.clone(),
            pr,
        })
        .unwrap();
        item.start_findings();
        *item.findings_mut().unwrap() = silent_opinion_ledger();
    }
    state
}

#[tokio::test]
async fn hold_restarted_opinions_sets_silent_opinion_idle_cause() {
    use std::path::Path;

    use agent_core::state::StopCause;

    let state = exhausted_silent_opinion_state();
    let daemon = Daemon::new(&state, None);
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let prompts_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    owner.pulls = Some(
        super::rounds::Pulls::new(
            Arc::new(
                agent_runtime::autopilot_prompts::AutopilotPrompts::load(&prompts_root, language)
                    .await
                    .unwrap(),
            ),
            Arc::new(
                agent_runtime::checks_prompts::ChecksPrompts::load(&prompts_root, language)
                    .await
                    .unwrap(),
            ),
            &owner.parts.settings,
        )
        .unwrap()
        .unwrap(),
    );

    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.hold_restarted_opinions().await.unwrap();

    let member = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::SilentOpinion)));

    let stopped_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
        .expect("task_status_changed row to stopped");
    assert_eq!(stopped_row.get("cause").map(String::as_str), Some("silent_opinion"));
}

#[tokio::test]
async fn reviewer_without_work_sets_idle_no_review_and_logs_cause() {
    use agent_core::state::{Crew, Member, MergeMode, State, TaskListText, Team, TeamMembers};

    use crate::fixtures::{investigator, member, normal, repo, team_id};

    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let list = "One item.\n\n1. Work\n[ ] 1.1 Fix\n    Do it.\n";
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(list.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    state
        .add_reviewer(&team_id(0), member(3, investigator("inv-1")))
        .unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    let stopped = owner.stop_reviewer_without_work(&task(3)).await.unwrap();
    assert!(stopped);

    let member = owner.parts.state.find_task(&task(3)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::NoReview));

    let stopped_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
        .expect("task_status_changed row to stopped");
    assert_eq!(stopped_row.get("cause").map(String::as_str), Some("no_review"));
}

#[tokio::test]
async fn finished_run_records_each_harness_stop_cause_and_logs_it() {
    use agent_core::state::StopCause;

    use crate::daemon::control::Halt;

    for stop_cause in [
        StopCause::RoundOverdue,
        StopCause::CommitCut,
        StopCause::LeadShift,
        StopCause::Swap,
        StopCause::SilentOpinion,
        StopCause::Investigation,
    ] {
        let mut state = pair_state();
        state
            .begin_run(
                &task(1),
                NewRun {
                    id: run(1),
                    at: at(10),
                    session: None,
                    rounds: Vec::new(),
                },
            )
            .unwrap();
        state
            .find_task_mut(&task(1))
            .unwrap()
            .1
            .transition(TaskStatus::Running)
            .unwrap();

        let daemon = Daemon::new(&state, None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.stop_causes.insert(task(1), stop_cause);
        owner.halts.insert(task(1), Halt::Stop);

        let events = LogEvents::default();
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

        owner
            .finished(
                &task(1),
                FinishedRun {
                    classified: Classified {
                        end: RunEnd::Stopped,
                        pause: None,
                    },
                    finish: RunFinish {
                        exit: ExitStatus::Code(143),
                        stopped_by: StoppedBy::Human,
                    },
                    progress: Progress::Nothing,
                    used_tool: false,
                    session: None,
                    final_message: None,
                },
            )
            .await
            .unwrap();

        let expected = IdleCause::Stopped(stop_cause);
        let member = owner.parts.state.find_task(&task(1)).unwrap().member;
        assert_eq!(member.status(), TaskStatus::Stopped, "{stop_cause:?}");
        assert_eq!(member.idle(), Some(expected), "{stop_cause:?}");

        let stopped_row = events
            .named("task_status_changed")
            .into_iter()
            .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
            .expect("task_status_changed row to stopped");
        assert_eq!(
            stopped_row.get("cause").map(String::as_str),
            Some(expected.as_str()),
            "{stop_cause:?}"
        );
    }
}

#[tokio::test]
async fn solo_run_done_with_item_in_flight_sets_idle_item_in_flight_and_logs_cause() {
    use agent_core::state::{Crew, ItemPhase, MergeMode, State, TaskListText, Team};

    use crate::fixtures::{member, normal, repo, team_id};

    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let list = "One item.\n\n1. Work\n[ ] 1.1 Fix\n    Do it.\n";
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(list.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let item_id: agent_core::ids::ItemId = "1.1".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round("round-20261111-153001-q1w2".parse().unwrap(), Some(item_id), at(4))
            .unwrap();
        team.item_mut(item_id)
            .unwrap()
            .advance(ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1.1".parse().unwrap(),
            })
            .unwrap();
    }
    state
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.idle(), Some(IdleCause::ItemInFlight));

    let waiting_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("waiting"))
        .expect("task_status_changed row to waiting");
    assert_eq!(waiting_row.get("cause").map(String::as_str), Some("item_in_flight"));
}
