//! Unit tests for the checklist wait calculation.

use super::waited_minutes;
use agent_core::state::Timestamp;

/// Parses a fixed RFC 3339 timestamp for the test.
fn ts(raw: &str) -> Timestamp {
    raw.parse().expect("valid test timestamp")
}

#[test]
fn backwards_clock_counts_as_zero_minutes_waited() {
    let asked = ts("2026-12-17T05:10:00Z");
    let earlier = ts("2026-12-17T05:05:00Z");

    assert_eq!(waited_minutes(earlier, asked), 0);
}

#[test]
fn forward_clock_counts_whole_elapsed_minutes() {
    let asked = ts("2026-12-17T05:00:00Z");
    let later = ts("2026-12-17T05:14:59Z");

    assert_eq!(waited_minutes(later, asked), 14);
}

/// A reporter of the history that ignores diagnostics; the test reads the stored rows directly.
#[derive(Debug)]
struct MuteReporter;

impl agent_runtime::history::Reporter for MuteReporter {
    fn report(&self, _problem: &agent_runtime::history::Problem) {}
}

/// Builds a temporary daemon owner with a crew worker and a queued, taken checklist request that has no owned journal.
async fn setup_carried_checklist() -> (
    crate::daemon::owner::fixture::Daemon,
    crate::daemon::owner::Owner,
    agent_runtime::history::Started,
    agent_runtime::agentbus::RequestId,
) {
    use std::str::FromStr;
    use std::sync::Arc;

    use crate::daemon::owner::fixture::{Daemon, agentbus_binary};
    use crate::fixtures::{at, member, normal, repo, task, team_id, worker as worker_participant};
    use agent_core::config::{AbsolutePath, Program};
    use agent_core::history::MaxTextBytes;
    use agent_core::ids::{AgentName, BranchName};
    use agent_core::state::{Crew, Member, MergeMode, State as DaemonState, TaskListText, Team, TeamMembers};
    use agent_runtime::agentbus::{BusTier, Delegation, MemberState, NewMember, NewTeam};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup};

    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(3), normal("claude-3"))],
        workers: vec![Member::new(task(2), worker_participant("claude-2"))],
    })
    .unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Check the carried checklist answer.\n".to_owned()).unwrap(),
        crew,
    );
    let mut state = DaemonState::new();
    state.insert_team(team).unwrap();

    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(MuteReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());

    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("claude-1".parse().unwrap()),
            members: [("claude-1", task(1)), ("claude-2", task(2))]
                .into_iter()
                .map(|(name, member_task)| {
                    (
                        name.parse().unwrap(),
                        NewMember {
                            task: member_task.clone(),
                            branch: "main".parse().unwrap(),
                            worktree: daemon
                                .home
                                .worktree_dir(&repo(), &member_task)
                                .to_str()
                                .unwrap()
                                .parse()
                                .unwrap(),
                            tier: BusTier::Normal,
                            state: MemberState::Active,
                            provider: None,
                        },
                    )
                })
                .collect(),
        })
        .await
        .unwrap();

    let title = "Checklist before the review of 1.1, first round";
    let worker: AgentName = "claude-2".parse().unwrap();
    let worktree = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::create_dir_all(&worktree).unwrap();
    let delegation = Delegation {
        step: None,
        team: team_id(0),
        requester: "claude-1".parse().unwrap(),
        task: task(1),
        repo: repo(),
        branch: BranchName::from_str("main").unwrap(),
        worktree: AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap(),
        dispatcher: Program::from_str(agentbus_binary().to_str().unwrap()).unwrap(),
        request: format!("{title}\nCheck the diff."),
        context: String::new(),
    };
    let request = owner
        .parts
        .bus
        .delegate_with_workers(&delegation, std::slice::from_ref(&worker))
        .await
        .unwrap();
    let taken = owner.parts.bus.helper_next(&worker).await.unwrap();
    assert!(taken.is_some(), "the worker takes the checklist request");
    owner.checklists.asked.insert(request, (at(0), title.to_owned()));
    (daemon, owner, started, request)
}

/// When a checklist request has no owned-request journal, `answer_requester` settles it through
/// `carry_answer_jobs` (`AnswerJobs::Carried`), which must render the checklist report, call
/// `checklist_answered` (logging `outcome = "reported"` and clearing `checklists.asked`), and rate the request `used`.
#[tokio::test]
async fn worker_checklist_carried_answer_logs_reported_and_clears_asked() {
    use crate::fixtures::{task, team_id};
    use agent_core::config::Secrets;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::agentbus::{DelegationStatus, HelperVerdict};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{HistoryLayer, Reader};
    use agent_runtime::worker_request::{Checked, Pending, Stage as PendingStage, write_pending};
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::prelude::*;

    let (daemon, mut owner, started, request) = setup_carried_checklist().await;
    let history_path = daemon.home.history_file();
    let pending = Pending {
        request,
        team: team_id(0),
        requester: "claude-1".parse().unwrap(),
        requester_task: task(1),
        worker: "claude-2".parse().unwrap(),
        worker_task: task(2),
        summary: "FLAGS: 1 — 8. src/a.txt:1 missing entry".to_owned(),
        run_seconds: 0,
        base: None,
        stage: PendingStage::Checked(Box::new(Checked {
            step: None,
            files: vec![],
            head: Some("89abcdef0123456789abcdef0123456789abcdef".to_owned()),
            committed: true,
            outside: vec![],
            found: None,
        })),
    };
    let task_dir = daemon.home.task_dir(&pending.worker_task);
    std::fs::create_dir_all(&task_dir).unwrap();
    write_pending(&task_dir, &pending).unwrap();

    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    owner
        .settle_worker_results(&team_id(0))
        .with_subscriber(dispatch)
        .await
        .unwrap();
    started.writer.close().unwrap();

    assert!(
        !owner.checklists.asked.contains_key(&request),
        "AnswerJobs::Carried must clear the checklist entry via checklist_answered"
    );
    let ended: Vec<_> = Reader::open(&history_path)
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event() == LogEvent::ReviewChecklistEnded)
        .collect();
    assert_eq!(ended.len(), 1, "expected one review_checklist_ended log: {ended:?}");
    assert_eq!(
        ended[0].fields().get("outcome").and_then(|v| v.as_str()),
        Some("reported"),
        "carried checklist answer must log outcome=reported: {:?}",
        ended[0].fields()
    );
    assert_eq!(
        ended[0].fields().get("request").and_then(|v| v.as_str()),
        Some(request.to_string().as_str()),
        "carried checklist answer must log request id: {:?}",
        ended[0].fields()
    );

    let messages = std::fs::read_to_string(daemon.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    assert!(
        messages.contains("The worker's checklist before the review")
            && messages.contains("8. src/a.txt:1 missing entry"),
        "carried checklist answer must send the worded report to the requester: {messages}"
    );

    let records = owner.parts.bus.helper_records(true).await.unwrap();
    let record = records
        .iter()
        .find(|record| record.entry.id == request)
        .expect("the checklist request is on the bus");
    assert_eq!(record.entry.status, DelegationStatus::Done);
    assert!(
        matches!(record.verdict, Some(HelperVerdict::Used)),
        "the harness must rate the carried checklist report as used: {:?}",
        record.verdict
    );
}
