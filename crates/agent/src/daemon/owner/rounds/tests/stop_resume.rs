//! A human stop abandons rounds, and a resume continues their identity through publication.

use agent_core::protocol::{
    Client, Command, ControlRequest, EventKind, Frame, Reply, Request, RequestId, SubscribeRequest, Target,
};
use agent_core::state::{ItemPhase, MergeMode, RoundEnd};
use agent_core::status::TaskStatus;

use super::rig::{ONE, PARALLEL, Rig, investigator, normal};
use crate::client::Connection;

/// Stop only the test team's tasks, waiting for the daemon's acknowledgement.
async fn stop_team(rig: &Rig, team: &agent_core::ids::TeamId) {
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Stop(ControlRequest {
                target: Target::Team(team.clone()),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

#[tokio::test]
async fn a_solo_task_stopped_and_resumed_reaches_a_pull_request() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold,work,hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        3,
        false,
    )
    .await;
    rig.start().await;
    let (mut events, _writer) = subscribe(&rig).await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig.status_is(&tasks[0], TaskStatus::Running).await;
    let id = state
        .team(&team)
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id()
        .clone();
    // The fake records its chosen action before the stop, so the resumed run executes work.
    rig.wait_for("the first fake run started", || {
        rig.runs(&tasks[0]) >= 1 && rig.worktree(&tasks[0]).join(".fake-prompt-1").exists()
    })
    .await;
    stop_team(&rig, &team).await;
    assert_eq!(
        rig.state().team(&team).unwrap().round(&id).unwrap().ended(),
        Some(RoundEnd::Abandoned)
    );
    rig.resume(&tasks[0]).await;
    assert!(rig.state().team(&team).unwrap().round(&id).unwrap().is_open());
    let state = rig
        .item_where("1.1", "a pull request after resume", |phase| {
            matches!(phase, ItemPhase::InReview { .. })
        })
        .await;
    let mut opened = Vec::new();
    while opened.len() < 2 {
        let line = tokio::time::timeout(super::rig::PATIENCE, crate::lines::read_line(&mut events, 1 << 24))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Frame::Event(event) = Frame::from_line(&line).unwrap()
            && let EventKind::RoundOpened { round, .. } = event.event
        {
            opened.push(round);
        }
    }
    assert_eq!(opened, [id.clone(), id.clone()]);
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    assert_eq!(found.rounds().len(), 1);
    let round = found.round_of("1.1".parse().unwrap()).unwrap();
    assert_eq!(round.id(), &id);
    assert!(round.is_open());
    assert_eq!(rig.github.pulls().len(), 1);
}

#[tokio::test]
async fn a_stop_still_abandons_the_rounds_of_the_team() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("gemini-1", "hold"),
            normal("claude-2", "hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        3,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-1", "gemini-1", "claude-2"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("claude-1"),
        )
        .await;
    for task in &tasks {
        rig.status_is(task, TaskStatus::Running).await;
    }
    let before = rig.state();
    let ids: Vec<_> = before
        .team(&team)
        .unwrap()
        .open_rounds()
        .map(|round| round.id().clone())
        .collect();
    assert_eq!(ids.len(), 2);
    stop_team(&rig, &team).await;
    let state = rig.state();
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    assert_eq!(found.rounds().len(), 2);
    assert_eq!(found.open_rounds().count(), 0);
    for id in ids {
        assert_eq!(found.round(&id).unwrap().ended(), Some(RoundEnd::Abandoned));
    }
}

#[tokio::test]
async fn assigning_work_reopens_its_abandoned_round_once() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::daemon::owner::teams::Look;
    use crate::fixtures::{at, solo_state, team_id};

    let mut state = solo_state();
    let team = team_id(0);
    let item = "1.1".parse().unwrap();
    let id: agent_core::ids::RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state.open_round(&team, id.clone(), Some(item), at(1)).unwrap();
    state
        .team_mut(&team)
        .unwrap()
        .advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/work".parse().unwrap(),
            },
        )
        .unwrap();
    state.close_round(&id, at(2), RoundEnd::Abandoned).unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut look = Look::default();

    owner.open_item_round(&team, item, at(3), &mut look).unwrap();

    assert!(owner.parts.state.team(&team).unwrap().round(&id).unwrap().is_open());
    assert!(look.changed);
    assert_eq!(
        look.events,
        vec![EventKind::RoundOpened {
            team: team.clone(),
            round: id.clone(),
            item: Some(item)
        }]
    );
    let mut again = Look::default();
    owner.open_item_round(&team, item, at(4), &mut again).unwrap();
    assert!(!again.changed);
    assert_eq!(again.events, Vec::new());
    assert_eq!(owner.parts.state.team(&team).unwrap().rounds().len(), 1);
}

/// Subscribe before the team starts so both the original and repeated opening are observable.
async fn subscribe(
    rig: &Rig,
) -> (
    tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
) {
    let (read, mut writer) = tokio::net::UnixStream::connect(rig.home.socket_file())
        .await
        .unwrap()
        .into_split();
    let mut reader = tokio::io::BufReader::new(read);
    let line = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Subscribe(SubscribeRequest { team: None }),
    )
    .to_line()
    .unwrap();
    crate::lines::write_line(&mut writer, &line).await.unwrap();
    let first = crate::lines::read_line(&mut reader, 1 << 24).await.unwrap().unwrap();
    assert!(
        matches!(Frame::from_line(&first).unwrap(), Frame::Response(_)),
        "{first}"
    );
    (reader, writer)
}

/// Two stopped tasks with independent abandoned items in the same team.
fn separately_stopped_items() -> agent_core::state::State {
    use crate::fixtures::{LIST, at, member, normal, repo, task, team_id};
    use agent_core::state::{Crew, State, TaskListText, Team, TeamMembers};
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    for (n, item, agent) in [(1, "1.1", "claude-1"), (2, "1.2", "claude-2")] {
        let id: agent_core::ids::RoundId = format!("round-20261111-15300{n}-q1w2").parse().unwrap();
        let item: agent_core::ids::ItemId = item.parse().unwrap();
        state.open_round(&team_id(0), id.clone(), Some(item), at(10)).unwrap();
        state
            .team_mut(&team_id(0))
            .unwrap()
            .advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: agent.parse().unwrap(),
                    branch: format!("agents/work-{n}").parse().unwrap(),
                },
            )
            .unwrap();
        state.close_round(&id, at(20), RoundEnd::Abandoned).unwrap();
        state
            .find_task_mut(&task(n))
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
    }
    state
}

#[tokio::test]
async fn assignment_reopens_only_the_assigned_item() {
    use crate::daemon::owner::{fixture::Daemon, teams::Look};
    use crate::fixtures::{at, team_id};
    let daemon = Daemon::new(&separately_stopped_items(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut look = Look::default();
    owner
        .open_item_round(&team_id(0), "1.1".parse().unwrap(), at(30), &mut look)
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    assert!(team.round_of("1.1".parse().unwrap()).unwrap().is_open());
    assert_eq!(
        team.round_of("1.2".parse().unwrap()).unwrap().ended(),
        Some(RoundEnd::Abandoned)
    );
    assert_eq!(look.events.len(), 1);
}

#[tokio::test]
async fn resume_reopens_only_the_reached_tasks_item_and_persists_it() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{task, team_id};
    let daemon = Daemon::new(&separately_stopped_items(), None);
    daemon.clock.advance(time::Duration::seconds(30));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let reply = owner
        .resume_request(
            &Client::Cli,
            &Target::Task(task(2)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(reply, Reply::Applied{ tasks, entry: None,} if tasks == vec![task(2)]));
    let state = owner.parts.store.load().await.unwrap();
    let team = state.team(&team_id(0)).unwrap();
    assert!(team.round_of("1.2".parse().unwrap()).unwrap().is_open());
    assert_eq!(
        team.round_of("1.1".parse().unwrap()).unwrap().ended(),
        Some(RoundEnd::Abandoned)
    );
    assert_eq!(state.find_task(&task(1)).unwrap().member.status(), TaskStatus::Stopped);
}

#[tokio::test]
async fn resumed_round_logs_its_identity_and_reopened_change() {
    use agent_core::log::LogEvent;
    use agent_runtime::history::Reader;
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold,work,hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        3,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig.status_is(&tasks[0], TaskStatus::Running).await;
    let id = state.team(&team).unwrap().rounds()[0].id().clone();
    stop_team(&rig, &team).await;
    rig.resume(&tasks[0]).await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    rig.stop().await.unwrap();
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let reopened: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::RoundChanged
                && row.fields().get("change").and_then(serde_json::Value::as_str) == Some("reopened")
        })
        .collect();
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0].team(), Some(&team));
    assert_eq!(reopened[0].rounds(), std::slice::from_ref(&id));
}

#[tokio::test]
async fn a_resume_whose_round_cannot_reopen_is_still_applied_and_the_round_stays_abandoned() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{task, team_id};
    // The clock starts before the opening of the abandoned rounds, so their reopening is refused.
    let daemon = Daemon::new(&separately_stopped_items(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let reply = owner
        .resume_request(
            &Client::Cli,
            &Target::Task(task(2)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(reply, Reply::Applied{ tasks, entry: None,} if tasks == vec![task(2)]));
    let state = owner.parts.store.load().await.unwrap();
    let team = state.team(&team_id(0)).unwrap();
    assert_eq!(
        team.round_of("1.2".parse().unwrap()).unwrap().ended(),
        Some(RoundEnd::Abandoned)
    );
}

/// The `event` and `change` fields of a warning record, the two that identify a refused reopening.
#[derive(Default)]
struct WarningFields {
    /// The `event` field of the record, empty when it has none.
    event: String,
    /// The `change` field of the record, empty when it has none.
    change: String,
}

impl tracing::field::Visit for WarningFields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "event" => self.event = value.to_owned(),
            "change" => self.change = value.to_owned(),
            _ => {}
        }
    }

    fn record_debug(&mut self, _field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {}
}

/// Collects the `change` of every `round_changed` warning, so a test can assert which refusals were logged.
#[derive(Clone, Default)]
struct RoundWarnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RoundWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut fields = WarningFields::default();
        event.record(&mut fields);
        if fields.event == agent_core::log::LogEvent::RoundChanged.as_str() {
            self.0.lock().unwrap().push(fields.change);
        }
    }
}

#[tokio::test]
async fn a_resume_whose_round_cannot_reopen_logs_a_reopen_failed_warning_and_replies_applied() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::task;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;
    // The clock starts before the opening of the abandoned rounds, so their reopening is refused after the resume.
    let daemon = Daemon::new(&separately_stopped_items(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let warnings = RoundWarnings::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(warnings.clone()));
    let reply = owner
        .resume_request(
            &Client::Cli,
            &Target::Task(task(2)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .with_subscriber(dispatch)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&reply, Reply::Applied{ tasks, entry: None,} if *tasks == vec![task(2)]),
        "{reply:?}"
    );
    assert_eq!(*warnings.0.lock().unwrap(), vec!["reopen_failed".to_owned()]);
}
