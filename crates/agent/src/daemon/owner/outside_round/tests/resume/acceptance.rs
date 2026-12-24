//! Acceptance checks for startup, durable decisions, unchanged state and unread messages.

use super::*;
use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::agentbus::{BusTier, MemberState, NewMember, NewTeam, Outgoing, Reader as BusReader, Recipient};
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
use std::sync::Arc;
use tracing::instrument::WithSubscriber;

mod lasting;

/// History failures must fail the acceptance check rather than vanish into diagnostics.
#[derive(Debug)]
struct ReportFailure;

impl agent_runtime::history::Reporter for ReportFailure {
    fn report(&self, problem: &agent_runtime::history::Problem) {
        panic!("unexpected history failure: {problem:?}");
    }
}

/// Configures member B and gives branch switching a real scratch repository.
fn prepare_b(daemon: &Daemon) {
    let path = daemon.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap().replace(
        "normal = [\"claude-1\", \"claude-2\"]",
        "normal = [\"claude-1\", \"claude-2\", \"claude-3\"]",
    );
    std::fs::write(path, format!("{config}\n[agents.claude-3]\ncli = \"claude\"\n")).unwrap();
    let worktree = daemon.scenario(3, "hold");
    for args in [
        vec!["checkout", "-B", "main"],
        vec![
            "-c",
            "user.name=Example",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&worktree)
            .output()
            .unwrap();
        assert!(output.status.success(), "git setup failed: {output:?}");
    }
    daemon.attach_origin(&worktree);
}

#[tokio::test]
async fn resumed_assignment_records_task_and_item_in_history_and_starts_in_its_new_round() {
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let path = daemon.home.root().join("assignment-history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(ReportFailure),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    owner
        .look_after(&team_id(0))
        .with_subscriber(tracing_subscriber::registry().with(layer))
        .await
        .unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Queued);
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let decisions: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::DecisionTaken && row.fields()["decision"] == "assign")
        .collect();
    assert_eq!(decisions.len(), 1);
    let input: String = serde_json::from_str(decisions[0].fields()["input"].as_str().unwrap()).unwrap();
    assert_eq!(input, format!("task={}, item=2.1", task(3)));
    let result: String = serde_json::from_str(decisions[0].fields()["result"].as_str().unwrap()).unwrap();
    assert_eq!(result, "resumed: stopped outside every round");
    let new_round = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .open_rounds()
        .find(|r| r.item() == Some("2.1".parse().unwrap()))
        .unwrap()
        .id()
        .clone();
    owner.start_queued().await.unwrap();
    let found = owner.parts.state.find_task(&task(3)).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Running);
    assert_eq!(found.member.runs().last().unwrap().rounds(), &[new_round]);
    assert!(!owner.outside_round_notice_claimed(&task(3)).await.unwrap());
}

#[tokio::test]
async fn three_looks_without_an_item_leave_saved_state_unchanged() {
    let daemon = Daemon::new(&team_with_no_pending_item(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    owner.save().await.unwrap();
    let before = std::fs::read(daemon.home.state_file()).unwrap();
    let state_before = owner.parts.state.to_json().unwrap();
    for _ in 0..3 {
        owner.look_after(&team_id(0)).await.unwrap();
        assert_eq!(status(&owner, 3), TaskStatus::Stopped);
        assert_eq!(std::fs::read(daemon.home.state_file()).unwrap(), before);
        assert_eq!(owner.parts.state.to_json().unwrap(), state_before);
    }
}

#[tokio::test]
async fn literal_legacy_notice_resumes_a_stopped_member() {
    let daemon = Daemon::new(&state_with_notice_fixture(), None);
    prepare_b(&daemon);
    let directory = daemon.home.task_dir(&task(3));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("outside-round-notice.json"),
        r#"{"after":"run-20261204-010009-f9f9","rearmed_by":null}"#,
    )
    .unwrap();
    let record = agent_runtime::outside_round_notice::read(&directory)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record,
        Record {
            after: Some("run-20261204-010009-f9f9".parse().unwrap()),
            rearmed_by: None
        }
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Queued);
}

#[tokio::test]
async fn a_bus_message_to_a_harness_stopped_member_remains_unread() {
    let daemon = Daemon::new(
        &team_with_no_pending_item(),
        Some(crate::daemon::owner::fixture::agentbus_binary()),
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("claude-1".parse().unwrap()),
            members: [("claude-1", 1), ("claude-2", 2), ("claude-3", 3)]
                .into_iter()
                .map(|(name, n)| {
                    (
                        name.parse().unwrap(),
                        NewMember {
                            task: task(n),
                            branch: format!("agents/{name}/task-{n}").parse().unwrap(),
                            worktree: daemon
                                .home
                                .worktree_dir(&repo(), &task(n))
                                .to_str()
                                .unwrap()
                                .parse()
                                .unwrap(),
                            tier: BusTier::Normal,
                            state: MemberState::Sleeping,
                            provider: None,
                        },
                    )
                })
                .collect(),
        })
        .await
        .unwrap();
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let agent: agent_core::ids::AgentName = "claude-3".parse().unwrap();
    owner
        .parts
        .bus
        .send(
            &"claude-1".parse().unwrap(),
            &Recipient::Agent(agent.clone()),
            &Outgoing::Chat {
                text: "message waits for useful work".to_owned(),
            },
        )
        .await
        .unwrap();
    let team = team_id(0);
    let task_b = task(3);
    let reader = BusReader {
        agent: &agent,
        team: &team,
        task: &task_b,
    };
    let before = owner.parts.bus.unread_messages(reader).await.unwrap();
    assert!(
        before
            .shown
            .iter()
            .any(|message| message.text.contains("message waits for useful work"))
    );
    for _ in 0..3 {
        owner.look_after(&team).await.unwrap();
        owner.start_queued().await.unwrap();
        assert_eq!(status(&owner, 3), TaskStatus::Stopped);
        assert_eq!(owner.parts.bus.unread_messages(reader).await.unwrap(), before);
    }
}

/// A notice record that cannot be parsed makes its member count as not claimed: the look of the team goes on and the
/// member stays stopped.
#[tokio::test]
async fn an_unreadable_notice_record_leaves_the_member_stopped_and_the_look_going() {
    let daemon = Daemon::new(&state_with_notice_fixture(), None);
    daemon.scenario(3, "hold");
    prepare_b(&daemon);
    std::fs::create_dir_all(daemon.home.task_dir(&task(3))).unwrap();
    std::fs::write(
        daemon.home.task_dir(&task(3)).join("outside-round-notice.json"),
        "not json",
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
}

/// A notice record that cannot be removed does not turn a stop that was already applied into a failed request.
#[tokio::test]
async fn a_stop_whose_notice_cannot_be_removed_still_answers() {
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    daemon.scenario(3, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let notice_path = daemon.home.task_dir(&task(3)).join("outside-round-notice.json");
    std::fs::remove_file(&notice_path).unwrap();
    std::fs::create_dir(&notice_path).unwrap();

    let answer = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;

    assert!(
        answer.is_ok(),
        "the stop is answered although its notice stays: {answer:?}"
    );
}

/// A stop is lasting also when its notice record cannot be removed: the readable record that stays is not taken for the
/// harness's stop by the look that follows.
#[tokio::test]
async fn a_stop_whose_notice_stays_readable_is_not_resumed_by_the_next_look() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let directory = daemon.home.task_dir(&task(3));
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();

    let answer = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(answer.is_ok(), "the stop is answered: {answer:?}");
    assert!(
        directory.join("outside-round-notice.json").try_exists().unwrap(),
        "the record stayed, so the test covers a readable record"
    );
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
}

/// A stop whose record could not be removed stays lasting for a daemon that starts afterwards: the record that stays
/// no longer counts as the harness's stop.
#[tokio::test]
async fn a_stop_whose_notice_stays_is_not_resumed_after_the_daemon_forgot_it() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    // The member has run before: a record can only be disarmed by naming a run the task has.
    let earlier: agent_core::ids::RunId = "run-20261204-010003-b3b3".parse().unwrap();
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(3),
            agent_core::state::NewRun {
                id: earlier.clone(),
                at: at(3),
                session: None,
                rounds: vec![],
            },
        )
        .unwrap();
    agent_runtime::outside_round_notice::write(
        &daemon.home.task_dir(&task(3)),
        &agent_runtime::outside_round_notice::Record {
            after: Some(earlier),
            rearmed_by: None,
        },
    )
    .await
    .unwrap();
    let directory = daemon.home.task_dir(&task(3));
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();

    let answer = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(answer.is_ok(), "the stop is answered: {answer:?}");
    owner.parts.state.clear_lasting_stop(&task(3));
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
}

/// A control the task refuses does not end a lasting stop: only a control that moved the task does.
#[tokio::test]
async fn a_refused_control_does_not_end_a_stop_whose_notice_stays() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let directory = daemon.home.task_dir(&task(3));
    let record = directory.join("outside-round-notice.json");
    // Neither the removal nor the rewrite can succeed: only the state's lasting stops keep the stop.
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
    let stopped = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    let paused = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Pause,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(stopped.is_ok(), "the stop is answered: {stopped:?}");
    assert!(paused.is_ok(), "the pause is answered: {paused:?}");
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
}

/// An unpause of the whole team refuses a stopped member, and the refusal leaves a lasting stop as it was.
#[tokio::test]
async fn a_refused_team_unpause_does_not_end_a_stop_whose_notice_stays() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let directory = daemon.home.task_dir(&task(3));
    std::fs::set_permissions(
        directory.join("outside-round-notice.json"),
        std::fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
    let stopped = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    let unpaused = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Unpause,
            &agent_core::protocol::Target::Team(team_id(0)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(stopped.is_ok(), "the stop is answered: {stopped:?}");
    assert!(unpaused.is_ok(), "the unpause is answered: {unpaused:?}");
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
}
