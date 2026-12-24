//! Stop the real owner precisely between settling and scheduling, then boot the daemon from its saved state.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::history::RunWhy;
use agent_core::log::LogEvent;
use agent_core::protocol::{AgentList, Client, Command, Reply, RunRequest};
use agent_core::state::{MergeMode, RunEnd, TaskListText};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::{Reader, Writer};
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::team_prompts::TeamPrompts;
use rand::{SeedableRng, rngs::StdRng};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::rig::{PATIENCE, Rig, investigator, normal, open_store};
use crate::daemon::owner::{MAX_RUNS, Message, Owner, OwnerParts};

/// Holds channel consumers while the test drives the same owner methods as the daemon loop.
struct Stepped {
    /// The production owner, with real engine, store and history.
    owner: Owner,
    /// The history writer to drain before restarting.
    writer: Option<Writer>,
    /// Notices are retained until settlement completes.
    _notices: mpsc::Receiver<crate::daemon::notifier::Delivery>,
    /// Events are retained until settlement completes.
    _events: broadcast::Receiver<agent_core::protocol::Event>,
}

/// Open a production owner without its scheduling loop, so the crash boundary requires no timing race.
async fn stepped(rig: &Rig) -> Stepped {
    let store = open_store(rig).await;
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let texts = Arc::new(HarnessPrompts::load(&prompts, language).await.unwrap());
    let opened = crate::daemon::history::open(&settings, &rig.home).await;
    let engine = RunEngine::new(EngineParts {
        store: Arc::clone(&store),
        texts: Arc::clone(&texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: rig.history_test_clock(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(20),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
    })
    .with_history(opened.history.clone());
    let (notices, deliveries) = mpsc::channel(64);
    let (events, kept) = broadcast::channel(64);
    let parts = OwnerParts {
        state: store.load().await.unwrap(),
        team_texts: Arc::new(TeamPrompts::load(&prompts, language).await.unwrap()),
        question_texts: Arc::new(QuestionsPrompts::load(&prompts, language).await.unwrap()),
        rules: Arc::new(PromptLoader::load(&prompts, language).await.unwrap()),
        bus: AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            rig.home.absolute_root().clone(),
        ),
        opens: None,
        engine,
        clock: rig.history_test_clock(),
        rng: StdRng::seed_from_u64(88),
        notices,
        events,
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        tick: Duration::from_millis(25),
        store,
        notifier: agent_runtime::notify::Notifier::from_config(
            settings.config.notifications(),
            &rig.home,
            &settings.secrets,
        ),
        free_space: agent_runtime::disk::SharedFreeSpace::new(rig.free_space.clone()),
        settings,
        texts,
    };
    Stepped {
        owner: Owner::new(parts, CancellationToken::new()).with_history(opened.history),
        writer: opened.writer,
        _notices: deliveries,
        _events: kept,
    }
}

#[tokio::test]
async fn restart_after_the_saved_turn_limit_resumes_once_and_keeps_the_budget() {
    for (scenario, expected) in [
        ("turn-limit,done", TaskStatus::Done),
        ("turn-limit", TaskStatus::Failed),
    ] {
        let mut rig = Rig::new(
            &[
                normal("claude-1", scenario),
                investigator("inv-r1", "done"),
                investigator("inv-r2", "done"),
            ],
            5,
            false,
        )
        .await;
        rig.pin_turn_limit_clock();
        let path = rig.home.config_file();
        let config = std::fs::read_to_string(&path).unwrap();
        // The rung of a new session is off: this test is about the budget of the same session.
        std::fs::write(
            path,
            format!("{config}\n[limits]\nturn_limit_resumes = 1\n[replacement]\nnew_sessions = 0\n"),
        )
        .unwrap();
        let mut step = stepped(&rig).await;
        let (reply, receive) = oneshot::channel();
        step.owner
            .handle(Message::Request {
                authority: agent_core::decide::control::Authority::Legacy,
                client: Client::Cli,
                command: Command::Run(RunRequest {
                    allow_unpushed_base: false,
                    repo: "example".parse().unwrap(),
                    checkout: rig.repo.to_str().unwrap().parse().unwrap(),
                    agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
                    task_list: TaskListText::new("Finish the work.".to_owned()).unwrap(),
                    coordinator: None,
                    merge: MergeMode::Autopilot,
                }),
                reply,
            })
            .await
            .unwrap();
        let Reply::Started { team, tasks, .. } = receive.await.unwrap().unwrap() else {
            panic!("team did not start")
        };
        step.owner.start_queued().await.unwrap();
        let joined = tokio::time::timeout(PATIENCE, step.owner.runs.join_next_with_id())
            .await
            .unwrap()
            .unwrap();
        step.owner.settle_joined(joined).await.unwrap();
        let saved = rig.state();
        assert_eq!(saved.find_task(&tasks[0]).unwrap().member.status(), TaskStatus::Queued);
        assert_eq!(rig.runs(&tasks[0]), 1);
        // Drop the owner before it can schedule: only its durable state is handed to the new daemon.
        drop(step.owner);
        crate::daemon::history::close(step.writer).await;
        rig.start().await;
        rig.state_where("resumed terminal status", |s| {
            s.find_task(&tasks[0]).unwrap().member.status() == expected
        })
        .await;
        rig.stop().await.unwrap();
        assert_eq!(rig.runs(&tasks[0]), 2);
        let rows = Reader::open(&rig.home.history_file())
            .unwrap()
            .runs_of_team(&team)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].end.as_ref().unwrap().value.end, RunEnd::TurnLimit);
        assert_eq!(rows[1].start.value.why, RunWhy::TurnLimit);
        assert_eq!(rows[0].start.value.session, rows[1].start.value.session);
        assert_eq!(
            rig.notifications().iter().filter(|n| n.contains("turn limit")).count(),
            usize::from(expected == TaskStatus::Failed)
        );
    }
}

#[tokio::test]
async fn turn_limit_without_a_session_fails_with_its_own_notice() {
    use crate::daemon::notice::Notice;

    let mut rig = Rig::new(
        &[
            normal("claude-1", "turn-limit"),
            investigator("inv-r1", "done"),
            investigator("inv-r2", "done"),
        ],
        5,
        false,
    )
    .await;
    rig.pin_turn_limit_clock();
    let mut step = stepped(&rig).await;
    let (reply, receive) = oneshot::channel();
    step.owner
        .handle(Message::Request {
            authority: agent_core::decide::control::Authority::Legacy,
            client: Client::Cli,
            command: Command::Run(RunRequest {
                allow_unpushed_base: false,
                repo: "example".parse().unwrap(),
                checkout: rig.repo.to_str().unwrap().parse().unwrap(),
                agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
                task_list: TaskListText::new("Finish the work.".to_owned()).unwrap(),
                coordinator: None,
                merge: MergeMode::Autopilot,
            }),
            reply,
        })
        .await
        .unwrap();
    let Reply::Started { team, tasks, .. } = receive.await.unwrap().unwrap() else {
        panic!("team did not start")
    };
    let now = "2026-11-16T00:00:00Z".parse().unwrap();
    {
        let mut team_mut = step.owner.parts.state.team_mut(&team).unwrap();
        let (_, mut member) = team_mut.find_mut(&tasks[0]).unwrap();
        member
            .begin_run("run-20261116-000000-0001".parse().unwrap(), now, None)
            .unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.end_run(now, RunEnd::TurnLimit).unwrap();
    }
    let (status, notice) = step.owner.turn_limit(&tasks[0]).unwrap();
    assert_eq!(status, TaskStatus::Failed);
    assert_eq!(notice, Some(Notice::TurnLimitNoSession));
    let context = step.owner.notice_context(&tasks[0], now, None).unwrap();
    let rendered = notice.unwrap().render(&step.owner.parts.texts, &context).unwrap();
    assert_eq!(rendered.title(), format!("❌ {}", context.repo));
    assert!(
        rendered
            .body()
            .contains("Note: claude-1: turn limit reached without a session")
    );
    assert!(rendered.body().contains("no session ID to resume"));
    assert!(!rendered.body().contains("consecutive turn-limit endings"));
}

#[tokio::test]
async fn one_explanation_event_links_every_item_round_of_the_pull_request() {
    use crate::daemon::owner::rounds::Pulls;
    use crate::daemon::owner::teams::Look;
    use agent_core::history::{HistoryEvent, Record};
    use agent_core::state::State;
    use agent_runtime::autopilot_prompts::AutopilotPrompts;
    use agent_runtime::checks_prompts::ChecksPrompts;

    let mut rig = Rig::new(&[
        normal("claude-1", "work,sleep"),
        investigator("inv-r1", "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TYP-3 work-1.txt:1 — units → document units\\n   CHECK: read work-1.txt"),
        investigator("inv-r2", "done:VERDICT: APPROVE"),
    ], 5, false).await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1"], super::rig::PARALLEL, MergeMode::Autopilot, None)
        .await;
    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();
    // Reproduce two items sharing a PR, as the coordinator's integration can produce.
    let mut saved: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    let found = &mut saved["teams"][0];
    let mut joined = found["items"][0].clone();
    joined["id"] = "2.1".into();
    found["items"][1] = joined;
    let second = found["rounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|round| round["item"] == "2.1")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let member = &mut found["crew"]["member"];
    member["status"] = "done".into();
    member["runs"].as_array_mut().unwrap().last_mut().unwrap()["state"]["end"] =
        serde_json::json!({"kind": "reported", "outcome": "DONE"});
    let run = member["runs"].as_array_mut().unwrap().last_mut().unwrap();
    run["started_at"] = run["state"]["at"].clone();
    for item in found["items"].as_array_mut().unwrap() {
        item["findings"]["verification"]["lead_message"] =
            "FINDING 1: EXPLAINED — the units are explicit\nSTATUS: DONE".into();
    }
    let state = State::from_json(&saved.to_string()).unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = state;
    step.owner.record_round(&team, &second);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = step.owner.parts.settings.config.language();
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&root, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&root, language).await.unwrap()),
        &step.owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    step.owner
        .check_fix_responses(&pulls, &team, &mut Look::default())
        .unwrap();
    let rounds = step
        .owner
        .rounds_of_items(&team, &["1.1".parse().unwrap(), "2.1".parse().unwrap()]);
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    for round in &rounds {
        let explained: Vec<_> = reader
            .round_records(round)
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.record {
                Record::Event(event) if matches!(event.event, HistoryEvent::FindingExplained { .. }) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(explained.len(), 1, "round {round}");
        assert_eq!(explained[0].rounds, rounds);
    }
}

#[tokio::test]
async fn verification_refreshes_accepted_explanations_from_the_actual_git_changes() {
    use super::rig::{ONE, git};
    use crate::daemon::owner::teams::Look;
    use agent_core::review_findings::Severity;
    use agent_core::state::{ItemPhase, State};
    use agent_core::status::ReviewVerdict;

    for (file, may_raise) in [("work-1.txt", true), ("unrelated.txt", false)] {
        let mut rig = Rig::new(&[
            normal("claude-1", "work,done:FINDING 1: EXPLAINED — units are explicit"),
            investigator("inv-r1", "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TYP-3 work-1.txt:1 — units → document units\\n   CHECK: read work-1.txt,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — explicit units"),
            investigator("inv-r2", "done:VERDICT: APPROVE,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — explicit units"),
        ], 5, false).await;
        rig.start().await;
        let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
        rig.item_where("1.1", "accepted explanation", |phase| {
            matches!(phase, ItemPhase::Approved { .. })
        })
        .await;
        rig.stop().await.unwrap();
        let state = rig.state();
        let item = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
        let ItemPhase::Approved { pr, .. } = item.phase() else {
            panic!("approved PR")
        };
        let pr = serde_json::to_value(pr).unwrap();
        let ledger = item.findings().unwrap();
        assert_eq!(ledger.entries()[0].finding.severity, Severity::Minor);
        assert_eq!(ledger.disputes().unwrap().accepted_heads.len(), 1);
        let worktree = rig.worktree(&tasks[0]);
        std::fs::write(worktree.join(file), "changed unit contract\n").unwrap();
        git(&worktree, &["add", file]);
        git(&worktree, &["commit", "-m", "Update the next verification input"]);
        let head = git(&worktree, &["rev-parse", "HEAD"]);
        // Resume at the scheduling boundary after a later fix: the new head still needs verification.
        let mut saved: serde_json::Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
        saved["teams"][0]["items"][0]["phase"] = serde_json::json!({"phase":"in_review", "pr":pr, "reviews":[]});
        saved["teams"][0]["rounds"][0]["state"] = serde_json::json!({"status":"open"});
        let mut step = stepped(&rig).await;
        step.owner.parts.state = State::from_json(&saved.to_string()).unwrap();
        let mut look = Look::default();
        step.owner.ask_for_reviews(&team, &mut look).await.unwrap();
        assert!(look.changed, "verification must be scheduled");
        let item = step
            .owner
            .parts
            .state
            .team(&team)
            .unwrap()
            .item("1.1".parse().unwrap())
            .unwrap();
        let ledger = item.findings().unwrap();
        let ItemPhase::InReview { reviews, .. } = item.phase() else {
            panic!("verification")
        };
        assert_eq!(reviews.len(), 2);
        assert_eq!(ledger.entries()[0].finding.severity, Severity::Minor);
        let raised = ledger.parse_report(
            "FINDING 1: RAISED [MAJOR] — changed unit contract",
            ReviewVerdict::RequestChanges,
        );
        match (may_raise, raised) {
            (true, Ok(report)) => assert_eq!(report.answers.len(), 1),
            (false, Err(error)) => assert_eq!(error.line, 1),
            (expected, outcome) => panic!("{file}: may_raise={expected}, got {outcome:?} at {head}"),
        }
        drop(step.owner);
        crate::daemon::history::close(step.writer).await;
    }
}

#[tokio::test]
async fn fix_responses_do_not_read_head_until_a_new_done_response_is_selected() {
    use crate::daemon::owner::rounds::Pulls;
    use crate::daemon::owner::teams::Look;
    use agent_core::state::State;
    use agent_runtime::autopilot_prompts::AutopilotPrompts;
    use agent_runtime::checks_prompts::ChecksPrompts;
    let mut rig = Rig::new(&[
        normal("claude-1", "work,sleep"),
        investigator("inv-r1", "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TYP-3 work-1.txt:1 — units → document units\\n   CHECK: read work-1.txt"),
        investigator("inv-r2", "done:VERDICT: APPROVE"),
    ], 5, false).await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();
    let worktree = rig.worktree(&tasks[0]);
    std::fs::rename(worktree.join(".git"), worktree.join(".git-held")).unwrap();
    let original: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    for mode in ["unfinished", "answered", "checked"] {
        let mut saved = original.clone();
        let found = &mut saved["teams"][0];
        if mode != "unfinished" {
            let run = found["crew"]["member"]["runs"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap();
            run["state"]["end"] = serde_json::json!({"kind":"reported", "outcome":"DONE"});
            let run_id = run["id"].clone();
            let disputes = &mut found["items"][0]["findings"]["disputes"];
            if mode == "answered" {
                disputes["answered_pass"] = 1.into();
            } else {
                disputes["checked_run"] = run_id;
            }
        }
        let mut step = stepped(&rig).await;
        step.owner.parts.state = State::from_json(&saved.to_string()).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
        let language = step.owner.parts.settings.config.language();
        let pulls = Pulls::new(
            Arc::new(AutopilotPrompts::load(&root, language).await.unwrap()),
            Arc::new(ChecksPrompts::load(&root, language).await.unwrap()),
            &step.owner.parts.settings,
        )
        .unwrap()
        .unwrap();
        let before = step.owner.parts.state.clone();
        let mut look = Look::default();
        let result = step.owner.read_fix_responses(&pulls, &team, &mut look).await;
        assert!(matches!(result, Ok(())), "{mode}: {result:?}");
        assert_eq!(step.owner.parts.state, before);
        assert!(!look.changed);
        drop(step.owner);
        crate::daemon::history::close(step.writer).await;
    }
}

#[tokio::test]
async fn opinion_inactivity_uses_review_patience_and_resets_on_output() {
    use agent_core::state::{OpinionFailure, OpinionStage, Timestamp};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[review]", "[review]\nreplace_after_minutes = 1"),
    )
    .unwrap();
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-1"],
            super::rig::ONE,
            agent_core::state::MergeMode::Autopilot,
            None,
        )
        .await;
    let running = rig
        .state_where("opinions running", |state| {
            let team = state.team(&team).unwrap();
            team.items()[0].findings().is_some_and(|ledger| {
                ledger.opinions().len() == 2
                    && ledger.opinions().values().all(|opinion| {
                        let OpinionStage::Assigned { task, .. } = &opinion.stage else {
                            return false;
                        };
                        team.find(task).unwrap().1.current_run().is_some()
                    })
            })
        })
        .await;
    rig.stop().await.unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = running;
    let pulls = opinion_pulls(&step.owner).await;
    let now = Timestamp::now(&step.owner.parts.clock).unwrap();
    step.owner.replace_silent_opinions(&pulls, &team, now).await.unwrap();
    let tasks: Vec<_> = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap()
        .opinions()
        .values()
        .map(|opinion| {
            let OpinionStage::Assigned { task, .. } = &opinion.stage else {
                panic!("assigned")
            };
            task.clone()
        })
        .collect();
    for task in &tasks {
        let run = step
            .owner
            .parts
            .state
            .find_task(task)
            .unwrap()
            .member
            .current_run()
            .unwrap();
        let file = rig.home.run_dir(task, run.id()).join("out.jsonl");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("activity\n");
        std::fs::write(file, text).unwrap();
    }
    let later = Timestamp::from_utc(now.as_utc() + time::Duration::minutes(2)).unwrap();
    step.owner.replace_silent_opinions(&pulls, &team, later).await.unwrap();
    assert!(
        step.owner.parts.state.team(&team).unwrap().items()[0]
            .findings()
            .unwrap()
            .opinions()
            .values()
            .all(|o| matches!(o.stage, OpinionStage::Assigned { .. }))
    );
    let quiet = Timestamp::from_utc(later.as_utc() + time::Duration::minutes(1)).unwrap();
    step.owner.replace_silent_opinions(&pulls, &team, quiet).await.unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    for number in ledger.opinions().keys() {
        assert_eq!(ledger.opinions()[number].stage, OpinionStage::Waiting);
        assert_eq!(ledger.opinion_attempts(*number).len(), 1);
        assert_eq!(
            ledger.opinion_attempts(*number)[0].failure,
            Some(OpinionFailure::Silent)
        );
    }
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

/// Loads the real opinion catalog for deterministic owner stepping.
async fn opinion_pulls(owner: &Owner) -> crate::daemon::owner::rounds::Pulls {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    crate::daemon::owner::rounds::Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn engine_failure_preserves_the_opinion_request_for_reassignment() {
    use agent_core::state::{OpinionFailure, OpinionStage};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    let running = rig
        .state_where("assigned opinion runs", |state| {
            let team = state.team(&team).unwrap();
            team.items()[0].findings().is_some_and(|ledger| {
                ledger.opinions().len() == 2
                    && ledger.opinions().values().all(|opinion| {
                        let OpinionStage::Assigned { task, .. } = &opinion.stage else {
                            return false;
                        };
                        team.find(task).unwrap().1.current_run().is_some()
                    })
            })
        })
        .await;
    rig.stop().await.unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = running;
    step.owner.pulls = Some(opinion_pulls(&step.owner).await);
    let (number, task) = {
        let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
            .findings()
            .unwrap();
        let (number, opinion) = ledger.opinions().first_key_value().unwrap();
        let OpinionStage::Assigned { task, .. } = &opinion.stage else {
            panic!("assigned")
        };
        (*number, task.clone())
    };
    step.owner
        .failed(&task, "injected engine boundary failure".to_owned())
        .await
        .unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    assert_eq!(ledger.opinions()[&number].stage, OpinionStage::Waiting);
    assert_eq!(ledger.opinion_attempts(number).len(), 1);
    assert_eq!(ledger.opinion_attempts(number)[0].failure, Some(OpinionFailure::Failed));
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn an_exhausted_opinion_ignores_a_late_successful_report() {
    use agent_core::state::OpinionStage;
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:FAILED"),
            investigator("inv-r2", "opinion-failure:FAILED"),
            investigator("inv-r3", "opinion-failure:FAILED"),
            investigator("inv-r4", "opinion-failure:FAILED"),
            investigator("inv-r5", "opinion-failure:FAILED"),
            investigator("inv-r6", "opinion-failure:FAILED"),
            investigator("inv-r7", "opinion-failure:FAILED"),
            investigator("inv-r8", "opinion-failure:FAILED"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    rig.wait_for("both terminal notices", || {
        rig.notifications()
            .iter()
            .filter(|notice| notice.contains("Second opinion needs attention"))
            .count()
            == 2
    })
    .await;
    rig.stop().await.unwrap();
    let mut step = stepped(&rig).await;
    let pulls = opinion_pulls(&step.owner).await;
    let before = step.owner.parts.state.clone();
    let task = match &before.team(&team).unwrap().items()[0]
        .findings()
        .unwrap()
        .opinions()
        .first_key_value()
        .unwrap()
        .1
        .stage
    {
        OpinionStage::Assigned { task, .. } => task.clone(),
        other => panic!("terminal assignment: {other:?}"),
    };
    let located = step.owner.locate(&task).unwrap();
    let result = step
        .owner
        .opinion_ended(
            &pulls,
            &task,
            &located,
            Some("OPINION: CONFIRMED\nLate café report.\nSTATUS: DONE"),
        )
        .await;
    assert!(matches!(result, Ok(true)), "{result:?}");
    assert_eq!(step.owner.parts.state, before);
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn restart_replaces_failed_legacy_opinion_tasks_with_surviving_worktrees() {
    use agent_core::state::{OpinionFailure, OpinionStage, State};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    rig.state_where("legacy assignments", |state| {
        state.team(&team).unwrap().items()[0].findings().is_some_and(|ledger| {
            ledger.opinions().len() == 2
                && ledger
                    .opinions()
                    .values()
                    .all(|opinion| matches!(opinion.stage, OpinionStage::Assigned { .. }))
        })
    })
    .await;
    rig.stop().await.unwrap();
    let mut wire: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    wire["schema_version"] = serde_json::json!(8);
    let finding = &mut wire["teams"][0]["items"][0]["findings"];
    finding.as_object_mut().unwrap().remove("opinion_attempts");
    let tasks: Vec<_> = finding["opinions"]
        .as_object()
        .unwrap()
        .values()
        .map(|opinion| opinion["stage"]["task"].clone())
        .collect();
    for member in wire["teams"][0]["reviewers"].as_array_mut().unwrap() {
        if tasks.contains(&member["task"]) {
            member["status"] = serde_json::json!("failed");
        }
    }
    let mut step = stepped(&rig).await;
    step.owner.parts.state = State::from_json(&wire.to_string()).unwrap();
    step.owner.pulls = Some(opinion_pulls(&step.owner).await);
    step.owner.hold_restarted_opinions().await.unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    for (number, opinion) in ledger.opinions() {
        assert_eq!(opinion.stage, OpinionStage::Waiting);
        assert_eq!(ledger.opinion_attempts(*number).len(), 1);
        assert_eq!(
            ledger.opinion_attempts(*number)[0].failure,
            Some(OpinionFailure::Interrupted)
        );
        assert_eq!(ledger.opinion_attempts(*number)[0].asked_at, None);
    }
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn launch_failure_preserves_the_opinion_request_for_reassignment() {
    use agent_core::state::{OpinionFailure, OpinionStage};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    let running = rig
        .state_where("assigned opinion runs", |state| {
            let team = state.team(&team).unwrap();
            team.items()[0].findings().is_some_and(|ledger| {
                ledger.opinions().len() == 2
                    && ledger.opinions().values().all(|opinion| {
                        let OpinionStage::Assigned { task, .. } = &opinion.stage else {
                            return false;
                        };
                        team.find(task).unwrap().1.current_run().is_some()
                    })
            })
        })
        .await;
    rig.stop().await.unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = running;
    step.owner.pulls = Some(opinion_pulls(&step.owner).await);
    let (number, task) = {
        let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
            .findings()
            .unwrap();
        let (number, opinion) = ledger.opinions().first_key_value().unwrap();
        let OpinionStage::Assigned { task, .. } = &opinion.stage else {
            panic!("assigned")
        };
        (*number, task.clone())
    };
    {
        let mut team = step.owner.parts.state.team_mut(&team).unwrap();
        let (_, mut member) = team.find_mut(&task).unwrap();
        member.transition(TaskStatus::Paused).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    step.owner
        .fail_to_start(&task, "injected launch boundary failure".to_owned())
        .await
        .unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    assert_eq!(ledger.opinions()[&number].stage, OpinionStage::Waiting);
    assert_eq!(ledger.opinion_attempts(number).len(), 1);
    assert_eq!(ledger.opinion_attempts(number)[0].failure, Some(OpinionFailure::Failed));
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn restart_replaces_questioned_legacy_opinion_tasks_with_surviving_worktrees() {
    use agent_core::state::{OpinionFailure, OpinionStage, State};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    rig.state_where("legacy assignments", |state| {
        state.team(&team).unwrap().items()[0].findings().is_some_and(|ledger| {
            ledger.opinions().len() == 2
                && ledger
                    .opinions()
                    .values()
                    .all(|opinion| matches!(opinion.stage, OpinionStage::Assigned { .. }))
        })
    })
    .await;
    rig.stop().await.unwrap();
    let mut wire: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    wire["schema_version"] = serde_json::json!(8);
    let finding = &mut wire["teams"][0]["items"][0]["findings"];
    finding.as_object_mut().unwrap().remove("opinion_attempts");
    let tasks: Vec<_> = finding["opinions"]
        .as_object()
        .unwrap()
        .values()
        .map(|opinion| opinion["stage"]["task"].clone())
        .collect();
    for member in wire["teams"][0]["reviewers"].as_array_mut().unwrap() {
        if tasks.contains(&member["task"]) {
            member["status"] = serde_json::json!("questions");
        }
    }
    let mut step = stepped(&rig).await;
    step.owner.parts.state = State::from_json(&wire.to_string()).unwrap();
    step.owner.pulls = Some(opinion_pulls(&step.owner).await);
    step.owner.hold_restarted_opinions().await.unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    for (number, opinion) in ledger.opinions() {
        assert_eq!(opinion.stage, OpinionStage::Waiting);
        assert_eq!(ledger.opinion_attempts(*number).len(), 1);
        assert_eq!(
            ledger.opinion_attempts(*number)[0].failure,
            Some(OpinionFailure::Interrupted)
        );
        assert_eq!(ledger.opinion_attempts(*number)[0].asked_at, None);
    }
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn restart_stops_replaced_paused_opinion_tasks() {
    use agent_core::state::{OpinionFailure, OpinionStage, State};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    rig.state_where("legacy assignments", |state| {
        state.team(&team).unwrap().items()[0].findings().is_some_and(|ledger| {
            ledger.opinions().len() == 2
                && ledger
                    .opinions()
                    .values()
                    .all(|opinion| matches!(opinion.stage, OpinionStage::Assigned { .. }))
        })
    })
    .await;
    rig.stop().await.unwrap();
    let mut wire: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    wire["schema_version"] = serde_json::json!(8);
    let finding = &mut wire["teams"][0]["items"][0]["findings"];
    finding.as_object_mut().unwrap().remove("opinion_attempts");
    let tasks: Vec<_> = finding["opinions"]
        .as_object()
        .unwrap()
        .values()
        .map(|opinion| opinion["stage"]["task"].clone())
        .collect();
    for member in wire["teams"][0]["reviewers"].as_array_mut().unwrap() {
        if tasks.contains(&member["task"]) {
            member["status"] = serde_json::json!("paused");
        }
    }
    let mut step = stepped(&rig).await;
    step.owner.parts.state = State::from_json(&wire.to_string()).unwrap();
    step.owner.pulls = Some(opinion_pulls(&step.owner).await);
    step.owner.hold_restarted_opinions().await.unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    for (number, opinion) in ledger.opinions() {
        assert_eq!(opinion.stage, OpinionStage::Waiting);
        assert_eq!(ledger.opinion_attempts(*number).len(), 1);
        assert_eq!(
            ledger.opinion_attempts(*number)[0].failure,
            Some(OpinionFailure::Interrupted)
        );
        assert_eq!(ledger.opinion_attempts(*number)[0].asked_at, None);
    }
    for task in &tasks {
        let task = task.as_str().unwrap().parse().unwrap();
        assert_eq!(
            step.owner
                .parts
                .state
                .team(&team)
                .unwrap()
                .find(&task)
                .unwrap()
                .1
                .status(),
            TaskStatus::Stopped
        );
    }
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn restart_stops_replaced_waiting_opinion_tasks() {
    use agent_core::state::{OpinionFailure, OpinionStage, State};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    rig.state_where("legacy assignments", |state| {
        state.team(&team).unwrap().items()[0].findings().is_some_and(|ledger| {
            ledger.opinions().len() == 2
                && ledger
                    .opinions()
                    .values()
                    .all(|opinion| matches!(opinion.stage, OpinionStage::Assigned { .. }))
        })
    })
    .await;
    rig.stop().await.unwrap();
    let mut wire: serde_json::Value = serde_json::from_str(&rig.state().to_json().unwrap()).unwrap();
    wire["schema_version"] = serde_json::json!(8);
    let finding = &mut wire["teams"][0]["items"][0]["findings"];
    finding.as_object_mut().unwrap().remove("opinion_attempts");
    let tasks: Vec<_> = finding["opinions"]
        .as_object()
        .unwrap()
        .values()
        .map(|opinion| opinion["stage"]["task"].clone())
        .collect();
    for member in wire["teams"][0]["reviewers"].as_array_mut().unwrap() {
        if tasks.contains(&member["task"]) {
            member["status"] = serde_json::json!("waiting");
        }
    }
    for task in &tasks {
        let task = task.as_str().unwrap().parse().unwrap();
        std::fs::remove_dir_all(rig.worktree(&task)).unwrap();
    }
    let mut step = stepped(&rig).await;
    step.owner.parts.state = State::from_json(&wire.to_string()).unwrap();
    step.owner.pulls = Some(opinion_pulls(&step.owner).await);
    step.owner.hold_restarted_opinions().await.unwrap();
    let ledger = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap();
    for (number, opinion) in ledger.opinions() {
        assert_eq!(opinion.stage, OpinionStage::Waiting);
        assert_eq!(ledger.opinion_attempts(*number).len(), 1);
        assert_eq!(
            ledger.opinion_attempts(*number)[0].failure,
            Some(OpinionFailure::Interrupted)
        );
        assert_eq!(ledger.opinion_attempts(*number)[0].asked_at, None);
    }
    for task in &tasks {
        let task = task.as_str().unwrap().parse().unwrap();
        assert_eq!(
            step.owner
                .parts
                .state
                .team(&team)
                .unwrap()
                .find(&task)
                .unwrap()
                .1
                .status(),
            TaskStatus::Stopped
        );
    }
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn a_reviewer_that_cannot_be_started_after_a_run_without_a_status_fails_when_the_start_failed() {
    use agent_core::state::{ActivityEnd, ActivityOutcome, ActivityRequest, Timestamp};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    let running = rig
        .state_where("a reviewer that runs", |state| {
            let team = state.team(&team).unwrap();
            team.activities().iter().any(|activity| {
                activity.request() == &ActivityRequest::FirstReview
                    && team
                        .find(activity.task())
                        .is_some_and(|(_, member)| member.current_run().is_some())
            })
        })
        .await;
    rig.stop().await.unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = running;
    let task = step
        .owner
        .parts
        .state
        .team(&team)
        .unwrap()
        .activities()
        .iter()
        .find(|activity| activity.request() == &ActivityRequest::FirstReview)
        .unwrap()
        .task()
        .clone();
    let ended = Timestamp::now(&step.owner.parts.clock).unwrap();
    {
        let mut team = step.owner.parts.state.team_mut(&team).unwrap();
        let (_, mut member) = team.find_mut(&task).unwrap();
        member.end_run(ended, RunEnd::NoStatus { exit_code: Some(1) }).unwrap();
        member.transition(TaskStatus::Paused).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    step.owner
        .fail_to_start(&task, "injected launch boundary failure".to_owned())
        .await
        .unwrap();
    let outcome = step
        .owner
        .parts
        .state
        .team(&team)
        .unwrap()
        .activities()
        .iter()
        .find(|activity| activity.task() == &task)
        .unwrap()
        .outcome()
        .clone();
    let ActivityOutcome::Finished { end, .. } = outcome else {
        panic!("the assignment ended")
    };
    assert_eq!(
        end,
        ActivityEnd::Failed {
            reason: Some(RunEnd::NoStatus { exit_code: None })
        }
    );
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
}

/// Starts a run of a team, leaves it going with a file in its worktree that nothing committed, and drops the owner: the
/// state a restart finds. Returns the team and the task; the restart's rig is the caller's.
async fn cut_a_run(rig: &Rig) -> (agent_core::ids::TeamId, agent_core::ids::TaskId) {
    let mut step = stepped(rig).await;
    let (reply, receive) = oneshot::channel();
    step.owner
        .handle(Message::Request {
            authority: agent_core::decide::control::Authority::Legacy,
            client: Client::Cli,
            command: Command::Run(RunRequest {
                allow_unpushed_base: false,
                repo: "example".parse().unwrap(),
                checkout: rig.repo.to_str().unwrap().parse().unwrap(),
                agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
                task_list: TaskListText::new("Finish the work.".to_owned()).unwrap(),
                coordinator: None,
                merge: MergeMode::Autopilot,
            }),
            reply,
        })
        .await
        .unwrap();
    let Reply::Started { team, tasks, .. } = receive.await.unwrap().unwrap() else {
        panic!("team did not start")
    };
    step.owner.start_queued().await.unwrap();
    std::fs::write(
        rig.worktree(&tasks[0]).join("uncommitted.txt"),
        b"kept by the snapshot\n",
    )
    .unwrap();
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
    (team, tasks[0].clone())
}

/// A rig of one normal agent and two investigators, as the restart tests use.
async fn rig_with_reviewers() -> Rig {
    Rig::new(
        &[
            normal("claude-1", "done"),
            investigator("inv-r1", "done"),
            investigator("inv-r2", "done"),
        ],
        5,
        false,
    )
    .await
}

#[tokio::test]
async fn a_restart_snapshots_the_worktree_of_a_run_that_was_cut() {
    let mut rig = rig_with_reviewers().await;
    let (team, task) = cut_a_run(&rig).await;

    rig.start().await;
    rig.stop().await.unwrap();

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let round = reader.rounds_of_team(&team).unwrap();
    let round = round.first().expect("the team opened a round").value.round.clone();
    let snapshots = reader.snapshots_of_round(&round).unwrap();
    let ours: Vec<_> = snapshots.iter().filter(|snapshot| snapshot.task == task).collect();
    assert_eq!(ours.len(), 1, "{snapshots:?}");
    assert_eq!(ours[0].number, 1);
    assert!(ours[0].bytes >= b"kept by the snapshot\n".len() as u64, "{:?}", ours[0]);
    let listed = std::process::Command::new("git")
        .args(["ls-tree", "-r", "--name-only", &ours[0].commit.to_string()])
        .current_dir(rig.worktree(&task))
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("uncommitted.txt"));
}

/// Records the two snapshot warnings in `observed`, each provoked by its cause in a restart: a snapshot above a limit of
/// zero megabytes, and a snapshot of a worktree that no longer exists.
pub(super) async fn record_snapshot_events(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut rig = rig_with_reviewers().await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[snapshot]\nwarn_mb = 0\n")).unwrap();
    cut_a_run(&rig).await;
    rig.start().await;
    rig.stop().await.unwrap();
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().any(|entry| entry.event() == LogEvent::SnapshotLarge),
        "{logs:?}"
    );
    observed.insert(LogEvent::SnapshotLarge);

    let mut rig = rig_with_reviewers().await;
    let (_team, task) = cut_a_run(&rig).await;
    std::fs::remove_dir_all(rig.worktree(&task)).unwrap();
    rig.start().await;
    rig.stop().await.unwrap();
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().any(|entry| entry.event() == LogEvent::SnapshotFailed),
        "{logs:?}"
    );
    observed.insert(LogEvent::SnapshotFailed);
}

#[tokio::test]
async fn a_graceful_stop_and_restart_snapshots_the_worktree_shows_it_in_round_status_and_finishes_the_round() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "gated,done"),
            investigator("inv-r1", "done"),
            investigator("inv-r2", "done"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1"], "Finish the work.", MergeMode::Autopilot, None)
        .await;
    let task = tasks[0].clone();
    let deadline = std::time::Instant::now() + PATIENCE;
    while !rig.worktree(&task).join(".fake-committed-1").exists() {
        assert!(std::time::Instant::now() < deadline, "first run did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    std::fs::write(
        rig.worktree(&task).join("uncommitted.txt"),
        b"kept across graceful stop\n",
    )
    .unwrap();

    rig.stop().await.unwrap();
    rig.start().await;
    rig.status_is(&task, TaskStatus::Done).await;

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let rounds = reader.rounds_of_team(&team).unwrap();
    let round = rounds.first().expect("the team opened a round").value.round.clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let snapshots = loop {
        let found = reader.snapshots_of_round(&round).unwrap();
        if found.iter().any(|snapshot| snapshot.task == task) {
            break found;
        }
        assert!(std::time::Instant::now() < deadline, "snapshot was not recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let ours: Vec<_> = snapshots.iter().filter(|snapshot| snapshot.task == task).collect();
    assert_eq!(ours.len(), 1, "{snapshots:?}");
    assert_eq!(ours[0].number, 1);

    let mut connection = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap();
    let activity = crate::commands::status::Activity::new(
        rig.home.clone(),
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
    );
    let mut rendered = Vec::new();
    crate::commands::status::status_active(
        &mut connection,
        Some(agent_core::protocol::Target::Round(round.clone())),
        &activity,
        &mut rendered,
    )
    .await
    .unwrap();
    let status_text = String::from_utf8(rendered).unwrap();
    assert!(
        status_text.contains(&format!("  snapshot {task} number 1 at ")),
        "round status must show the task's snapshot: {status_text}"
    );
    assert!(
        status_text.contains(&format!("{} bytes\n", ours[0].bytes)),
        "round status must show the snapshot's byte count: {status_text}"
    );

    rig.stop().await.unwrap();

    let listed = std::process::Command::new("git")
        .args(["ls-tree", "-r", "--name-only", &ours[0].commit.to_string()])
        .current_dir(rig.worktree(&task))
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).contains("uncommitted.txt"));
}

/// A stepped owner whose team has one item in review, its first reviewer's review still to come, with
/// `replace_after_minutes = 15`; with the rig, the team, the reviewer's task and when its review was asked.
async fn a_review_to_come() -> (
    Rig,
    Stepped,
    agent_core::ids::TeamId,
    agent_core::ids::TaskId,
    agent_core::state::Timestamp,
) {
    use agent_core::state::{ItemPhase, ReviewOutcome};
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
            investigator("inv-r3", "sleep"),
        ],
        1,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[review]", "[review]\nreplace_after_minutes = 15"),
    )
    .unwrap();
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    let in_review = rig
        .state_where("two reviews asked and both reviewers waiting", |state| {
            let team = state.team(&team).unwrap();
            team.reviewers().len() == 2
                && team
                    .reviewers()
                    .iter()
                    .all(|member| member.status() == TaskStatus::Waiting && member.current_run().is_none())
                && team.items().iter().any(|item| {
                    matches!(item.phase(), ItemPhase::InReview { reviews, .. }
                        if reviews.iter().all(|review| matches!(review.outcome, ReviewOutcome::Pending)))
                })
        })
        .await;
    rig.stop().await.unwrap();
    let (task, requested_at) = in_review
        .team(&team)
        .unwrap()
        .items()
        .iter()
        .find_map(|item| match item.phase() {
            ItemPhase::InReview { reviews, .. } => Some((reviews[0].task.clone(), reviews[0].requested_at)),
            _ => None,
        })
        .unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = in_review;
    (rig, step, team, task, requested_at)
}

/// Gives the reviewer `task` one run for each of `ends`, the minutes after `asked` it ended and how, then pauses it as
/// the harness does after a refusal of its provider.
fn runs_then_paused(
    step: &mut Stepped,
    task: &agent_core::ids::TaskId,
    asked: agent_core::state::Timestamp,
    ends: &[(i64, RunEnd)],
) {
    let seconds = |n: i64| agent_core::state::Timestamp::from_utc(asked.as_utc() + time::Duration::seconds(n)).unwrap();
    let (_, mut member) = step.owner.parts.state.find_task_mut(task).unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    for (number, (minute, end)) in ends.iter().enumerate() {
        let id = format!("run-20261123-2140{number:02}-r234").parse().unwrap();
        member.begin_run(id, seconds(minute * 60 - 30), None).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.end_run(seconds(minute * 60), end.clone()).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    member.transition(TaskStatus::Paused).unwrap();
}

/// The tasks of the reviewers whose reviews `step`'s owner gives to another investigator `minutes` after `asked`.
fn gone_after(
    step: &Stepped,
    team: &agent_core::ids::TeamId,
    asked: agent_core::state::Timestamp,
    minutes: i64,
) -> Vec<agent_core::ids::TaskId> {
    let now = agent_core::state::Timestamp::from_utc(asked.as_utc() + time::Duration::minutes(minutes)).unwrap();
    step.owner
        .reviews_that_do_not_come(team, now)
        .into_iter()
        .map(|gone| gone.task)
        .collect()
}

// Rule: a reviewer that its provider refuses again and again with pauses shorter than `replace_after_minutes` is given
// to another investigator once the patience since the request is over (issue #234: five rate limits 8 minutes apart
// kept a review waiting until the human stopped the reviewer).
#[tokio::test]
async fn a_reviewer_refused_again_and_again_by_its_provider_is_replaced_after_the_patience() {
    let (_rig, mut step, team, task, asked) = a_review_to_come().await;
    let refused = [
        (1, RunEnd::RateLimited),
        (9, RunEnd::RateLimited),
        (17, RunEnd::RateLimited),
        (26, RunEnd::RateLimited),
    ];
    runs_then_paused(&mut step, &task, asked, &refused);
    counted_refusals(&mut step, &task, 4);

    assert_eq!(gone_after(&step, &team, asked, 27), vec![task]);
    crate::daemon::history::close(step.writer).await;
}

// Rule: a reviewer that worked after the request and was refused only since has its patience counted from its work, so
// it is not replaced before the patience is over.
#[tokio::test]
async fn a_reviewer_refused_after_it_worked_waits_the_patience_from_its_work() {
    let (_rig, mut step, team, task, asked) = a_review_to_come().await;
    let worked = [
        (
            20,
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Sleeping,
            },
        ),
        (24, RunEnd::RateLimited),
    ];
    runs_then_paused(&mut step, &task, asked, &worked);

    assert_eq!(
        gone_after(&step, &team, asked, 30),
        Vec::<agent_core::ids::TaskId>::new()
    );
    assert_eq!(gone_after(&step, &team, asked, 35), vec![task]);
    crate::daemon::history::close(step.writer).await;
}

/// Records that the reviewer `task` was refused `refusals` times in a row by its provider, as the daemon did when its
/// last run ended.
fn counted_refusals(step: &mut Stepped, task: &agent_core::ids::TaskId, refusals: u32) {
    step.owner.parts.state.record_limit_refusals(task.clone(), refusals);
}

// Rule: a reviewer refused again after its retry is replaced as soon as the refusal rule says so, without waiting for
// `replace_after_minutes` (issue #234).
#[tokio::test]
async fn a_reviewer_refused_after_its_retry_is_replaced_at_once() {
    let (_rig, mut step, team, task, asked) = a_review_to_come().await;
    runs_then_paused(
        &mut step,
        &task,
        asked,
        &[(1, RunEnd::RateLimited), (9, RunEnd::RateLimited)],
    );
    counted_refusals(&mut step, &task, 2);

    assert_eq!(gone_after(&step, &team, asked, 10), vec![task]);
    crate::daemon::history::close(step.writer).await;
}

// Rule: a reviewer refused once keeps its review: it is tried again after its pause in the same session.
#[tokio::test]
async fn a_reviewer_refused_once_is_kept() {
    let (_rig, mut step, team, task, asked) = a_review_to_come().await;
    runs_then_paused(&mut step, &task, asked, &[(1, RunEnd::RateLimited)]);
    counted_refusals(&mut step, &task, 1);

    assert_eq!(
        gone_after(&step, &team, asked, 2),
        Vec::<agent_core::ids::TaskId>::new()
    );
    crate::daemon::history::close(step.writer).await;
}

// Rule: a quota whose named reset is further away than `limit_wait_minutes` changes the agent at its first refusal.
#[tokio::test]
async fn a_reviewer_whose_quota_resets_after_the_wait_limit_is_replaced_at_its_first_refusal() {
    let (_rig, mut step, team, task, asked) = a_review_to_come().await;
    let reset = agent_core::state::Timestamp::from_utc(asked.as_utc() + time::Duration::hours(5)).unwrap();
    let quota = RunEnd::QuotaExhausted { resets_at: Some(reset) };
    runs_then_paused(&mut step, &task, asked, &[(1, quota)]);
    counted_refusals(&mut step, &task, 1);

    assert_eq!(gone_after(&step, &team, asked, 2), vec![task]);
    crate::daemon::history::close(step.writer).await;
}

// Rule: a reviewer that is quiet for another reason (here: its run was stopped, then the human paused it) is replaced
// by `replace_after_minutes` as before, whatever the refusals it had earlier.
#[tokio::test]
async fn a_reviewer_quiet_for_another_reason_is_replaced_after_the_patience() {
    let (_rig, mut step, team, task, asked) = a_review_to_come().await;
    runs_then_paused(
        &mut step,
        &task,
        asked,
        &[(1, RunEnd::RateLimited), (5, RunEnd::Stopped)],
    );

    assert_eq!(
        gone_after(&step, &team, asked, 14),
        Vec::<agent_core::ids::TaskId>::new()
    );
    assert_eq!(gone_after(&step, &team, asked, 21), vec![task]);
    crate::daemon::history::close(step.writer).await;
}

#[tokio::test]
async fn silent_opinion_records_its_stop_cause_in_run_ended() {
    use agent_core::state::{OpinionStage, Timestamp};

    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-failure:HOLD"),
            investigator("inv-r2", "opinion-failure:HOLD"),
            investigator("inv-r3", "opinion-failure:HOLD"),
            investigator("inv-r4", "opinion-failure:HOLD"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1"], super::rig::ONE, MergeMode::Autopilot, None)
        .await;
    let running = rig
        .state_where("opinion runs ready for a quiet interval", |state| {
            let team = state.team(&team).unwrap();
            team.items()[0].findings().is_some_and(|ledger| {
                ledger.opinions().len() == 2
                    && ledger.opinions().values().all(|opinion| {
                        let OpinionStage::Assigned { task, .. } = &opinion.stage else {
                            return false;
                        };
                        team.find(task).unwrap().1.current_run().is_some()
                    })
            })
        })
        .await;
    rig.stop().await.unwrap();
    let mut step = stepped(&rig).await;
    step.owner.parts.state = running;
    let tasks: Vec<_> = step.owner.parts.state.team(&team).unwrap().items()[0]
        .findings()
        .unwrap()
        .opinions()
        .values()
        .map(|opinion| {
            let OpinionStage::Assigned { task, .. } = &opinion.stage else {
                panic!("assigned opinion")
            };
            task.clone()
        })
        .collect();
    for task in &tasks {
        step.owner.cancels.insert(task.clone(), CancellationToken::new());
    }
    let log = crate::daemon::owner::stop_log::StopLog::default();
    let _capture = log.subscribe();
    let pulls = opinion_pulls(&step.owner).await;
    let now = Timestamp::now(&step.owner.parts.clock).unwrap();
    step.owner.replace_silent_opinions(&pulls, &team, now).await.unwrap();
    let quiet = Timestamp::from_utc(now.as_utc() + time::Duration::minutes(60)).unwrap();

    step.owner.replace_silent_opinions(&pulls, &team, quiet).await.unwrap();
    for task in &tasks {
        assert!(step.owner.cancels.get(task).unwrap().is_cancelled());
        step.owner.interrupted(task, None).await.unwrap();
    }

    let causes = log.causes();
    drop(step.owner);
    crate::daemon::history::close(step.writer).await;
    assert_eq!(causes, vec!["silent_opinion", "silent_opinion"]);
}
