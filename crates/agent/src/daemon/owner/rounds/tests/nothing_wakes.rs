//! Bounded recovery of rounds with no scheduling obligation, driven by the fixture clock.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agent_runtime::agentbus::{BusTier, MemberState, NewMember, NewTeam};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::*;
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::agentbus_binary;

/// The fields of each recovery log row.
#[derive(Clone, Default)]
struct Wakes(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl tracing_subscriber::Layer<tracing_subscriber::Registry> for Wakes {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, Registry>) {
        /// Structured fields recorded without depending on the new catalog variant.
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
        if fields.0.get("event").map(String::as_str) == Some("round_nothing_woken") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

/// An idle round and its real bus, with the lead done and the item's member sleeping when requested.
async fn fixture(sleeping: bool) -> (Daemon, Owner, crate::daemon::owner::fixture::Sinks, TeamId, RoundId) {
    let (mut state, team, round) = round_of_waiting_tasks(false);
    if !sleeping {
        let mut found = state.team_mut(&team).unwrap();
        for number in [2, 3, 4] {
            let (_, mut member) = found.find_mut(&task(number)).unwrap();
            member.transition(TaskStatus::Done).unwrap();
        }
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.set_pulls(pulls_of(&owner).await.unwrap());
    let found = owner.parts.state.team(&team).unwrap();
    assert_eq!(
        owner.waiting_for(found, found.round(&round).unwrap()),
        Some(Waiting::Defect)
    );
    let members = found
        .crew()
        .roster()
        .iter()
        .map(|(_, member)| {
            let name = member.agent().agent_name();
            (
                name,
                NewMember {
                    task: member.task().clone(),
                    branch: format!("agents/{}/work", member.agent().agent_name()).parse().unwrap(),
                    worktree: daemon.home.absolute_root().clone(),
                    tier: BusTier::Normal,
                    state: MemberState::Sleeping,
                    provider: None,
                },
            )
        })
        .collect();
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team.clone(),
            repo: found.repo().clone(),
            lead: Some("inv-opus".parse().unwrap()),
            members,
        })
        .await
        .unwrap();
    (daemon, owner, sinks, team, round)
}

/// Harness chats recorded on the fixture bus; a missing log means no messages yet.
fn chats(daemon: &Daemon) -> Vec<serde_json::Value> {
    let text = match std::fs::read_to_string(daemon.home.root().join("bus/messages.jsonl")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("cannot read fixture bus messages: {error}"),
    };
    text.lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus" && message["kind"] == "chat")
        .collect()
}

#[tokio::test]
async fn a_round_waiting_for_nothing_wakes_its_sleeping_member_after_five_minutes() {
    let (daemon, mut owner, _sinks, team, round) = fixture(true).await;
    let wakes = Wakes::default();
    let subscriber = tracing_subscriber::registry().with(wakes.clone());
    async {
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
        daemon.clock.advance(time::Duration::seconds(299));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
        assert_eq!(chats(&daemon), Vec::<serde_json::Value>::new());
        daemon.clock.advance(time::Duration::seconds(1));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
    }
    .with_subscriber(subscriber)
    .await;
    let messages = chats(&daemon);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["to"], "claude-1");
    assert_eq!(messages[0]["team"], team.as_str());
    let rows = wakes.0.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("team"), Some(&team.to_string()));
    assert_eq!(rows[0].get("round"), Some(&round.to_string()));
    assert_eq!(rows[0].get("task"), Some(&task(2).to_string()));
    assert_eq!(rows[0].get("count"), Some(&"1".to_owned()));
    let text = messages[0]["text"].as_str().unwrap();
    assert!(
        text.contains(round.as_str()) && text.contains("1.1") && text.contains("reserve"),
        "{text}"
    );
}

/// The round of [`fixture`] with the lead waiting after its done report instead of done, as in a live round.
fn waiting_lead_round() -> (State, TeamId, RoundId) {
    let mut state = team_state();
    let team_id = team_id(0);
    let round: RoundId = "round-20261119-090000-wait".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id).unwrap();
        let item = "1.1".parse().unwrap();
        team.open_round(round.clone(), Some(item), at(10)).unwrap();
        team.advance_item(item, in_progress()).unwrap();
        team.begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(20),
                session: None,
                rounds: vec![round.clone()],
            },
        )
        .unwrap();
        let (_, mut lead) = team.find_mut(&task(1)).unwrap();
        lead.transition(TaskStatus::Running).unwrap();
        lead.end_run(at(30), LEAD_DONE).unwrap();
        lead.transition(TaskStatus::Waiting).unwrap();
    }
    for number in [2, 3, 4] {
        make_wait(&mut state, &team_id, number);
    }
    (state, team_id, round)
}

/// [`fixture`] with a waiting lead: the lead is first in the roster and in the round, so it must not take the wake.
async fn fixture_with_waiting_lead() -> (Daemon, Owner, crate::daemon::owner::fixture::Sinks, TeamId, RoundId) {
    let (state, team, round) = waiting_lead_round();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.set_pulls(pulls_of(&owner).await.unwrap());
    let found = owner.parts.state.team(&team).unwrap();
    let members = found
        .crew()
        .roster()
        .iter()
        .map(|(_, member)| {
            let name = member.agent().agent_name();
            (
                name,
                NewMember {
                    task: member.task().clone(),
                    branch: format!("agents/{}/work", member.agent().agent_name()).parse().unwrap(),
                    worktree: daemon.home.absolute_root().clone(),
                    tier: BusTier::Normal,
                    state: MemberState::Sleeping,
                    provider: None,
                },
            )
        })
        .collect();
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team.clone(),
            repo: found.repo().clone(),
            lead: Some("inv-opus".parse().unwrap()),
            members,
        })
        .await
        .unwrap();
    (daemon, owner, sinks, team, round)
}

// The lead is first in the roster and in the round: the sleeping item holder must be woken, because the lead only
// gets the wake when no member sleeps.
#[tokio::test]
async fn a_waiting_lead_does_not_take_the_wake_from_its_sleeping_member() {
    let (daemon, mut owner, _sinks, team, round) = fixture_with_waiting_lead().await;
    let wakes = Wakes::default();
    let subscriber = tracing_subscriber::registry().with(wakes.clone());
    async {
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
        daemon.clock.advance(time::Duration::seconds(300));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
    }
    .with_subscriber(subscriber)
    .await;
    let messages = chats(&daemon);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["to"], "claude-1");
    let rows = wakes.0.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("round"), Some(&round.to_string()));
    assert_eq!(rows[0].get("task"), Some(&task(2).to_string()));
}

#[tokio::test]
async fn a_round_waiting_for_nothing_with_no_sleeping_member_wakes_the_lead() {
    let (daemon, mut owner, _sinks, team, _round) = fixture(false).await;
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::seconds(300));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    let messages = chats(&daemon);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["to"], "inv-opus");
}

#[tokio::test]
async fn a_round_waiting_for_nothing_is_woken_three_times_then_the_human_is_told() {
    let (daemon, mut owner, _sinks, team, _round) = fixture(true).await;
    let (notices, mut deliveries) = tokio::sync::mpsc::channel(16);
    owner.parts.notices = notices;
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    for seconds in [300, 600, 600] {
        daemon.clock.advance(time::Duration::seconds(seconds));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
    }
    assert_eq!(chats(&daemon).len(), 3);
    assert!(matches!(
        deliveries.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    daemon.clock.advance(time::Duration::seconds(599));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    assert!(
        matches!(
            deliveries.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ),
        "no human notice before +2100 seconds"
    );
    daemon.clock.advance(time::Duration::seconds(1));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    let notice = deliveries.try_recv().expect("one human notice at +2100 seconds");
    assert_eq!(notice.subject.team(), Some(&team));
    assert_eq!(notice.subject.task(), Some(&task(1)));
    assert!(
        notice
            .notification
            .body()
            .contains("still waits for nothing after three recovery wakes"),
        "the notice is the wait-for-nothing notice, its body is {:?}",
        notice.notification.body()
    );
    daemon.clock.advance(time::Duration::seconds(1900));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    assert_eq!(chats(&daemon).len(), 3);
    assert!(matches!(
        deliveries.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn a_round_that_stops_waiting_for_nothing_is_not_woken() {
    let (daemon, mut owner, _sinks, team, round) = fixture(true).await;
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::seconds(200));
    owner.watch.waits.insert(round.clone(), Obligation::FreeInvestigator);
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::seconds(100));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    assert_eq!(chats(&daemon), Vec::<serde_json::Value>::new());
    owner.watch.waits.remove(&round);
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    daemon.clock.advance(time::Duration::seconds(299));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    assert_eq!(chats(&daemon), Vec::<serde_json::Value>::new());
    daemon.clock.advance(time::Duration::seconds(1));
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    assert_eq!(chats(&daemon).len(), 1);
}

/// The fields of each failed delivery log row, recorded without depending on the catalog variant.
#[derive(Clone, Default)]
struct Refusals(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl tracing_subscriber::Layer<tracing_subscriber::Registry> for Refusals {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, Registry>) {
        /// Structured fields of one event, as text.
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
        if fields.0.get("event").map(String::as_str) == Some("notification_failed") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

#[tokio::test]
async fn a_refused_nothing_wake_is_logged_and_retried_at_the_next_look() {
    let (daemon, mut owner, _sinks, team, _round) = fixture(true).await;
    // The bus no longer takes chats for the team, so the chat of the wake is refused.
    owner.parts.bus.team_done(&team).await.unwrap();
    let refusals = Refusals::default();
    let subscriber = tracing_subscriber::registry().with(refusals.clone());
    async {
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
        daemon.clock.advance(time::Duration::seconds(300));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .expect("a refused wake does not fail the look");
        daemon.clock.advance(time::Duration::seconds(1));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .expect("the next look retries the wake");
    }
    .with_subscriber(subscriber)
    .await;
    assert_eq!(chats(&daemon), Vec::<serde_json::Value>::new());
    let rows = refusals.0.lock().unwrap();
    assert_eq!(rows.len(), 2, "one warning per refused look");
    assert_eq!(rows[0].get("team"), Some(&team.to_string()));
    assert_eq!(rows[0].get("task"), Some(&task(2).to_string()));
}

#[tokio::test]
async fn a_closed_team_loses_the_wake_episodes_of_its_rounds() {
    let (_daemon, mut owner, _sinks, team, round) = fixture(true).await;
    owner
        .wake_nothing_rounds(&team, &owner.round_waits(&team))
        .await
        .unwrap();
    assert!(owner.watch.nothing.contains_key(&round));
    owner.closed.insert(team.clone());
    owner.drop_closed_waits();
    assert!(owner.watch.nothing.is_empty());
}

#[tokio::test]
async fn a_refused_nothing_wake_does_not_stop_the_team_life_of_the_daemon() {
    let (daemon, mut owner, _sinks, team, _round) = fixture(true).await;
    // The bus refuses the chat of the wake, as it does for a team that is lost or closed.
    owner.parts.bus.team_done(&team).await.unwrap();
    owner.looks.insert(team.clone());
    owner
        .team_life()
        .await
        .expect("a refused wake does not end the daemon's life");
    daemon.clock.advance(time::Duration::seconds(300));
    owner.looks.insert(team.clone());
    owner
        .team_life()
        .await
        .expect("the wake at five minutes does not end the daemon's life");
}
