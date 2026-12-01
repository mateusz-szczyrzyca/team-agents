//! Shift and startup reconciliation against an isolated real bus.
use super::super::fixture::{Daemon, agentbus_binary, pair_state};
use super::*;
use crate::fixtures::{at, repo, task, team_id};
use agent_core::state::State;
use agent_runtime::agentbus::{BusTeam, BusTier, NewMember, NewTeam};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

/// The fixture's original bus records, before any daemon-only trade.
async fn create_bus(owner: &Owner) {
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("claude-1".parse().unwrap()),
            members: [("claude-1", 1), ("claude-2", 2)]
                .into_iter()
                .map(|(name, n)| {
                    (
                        name.parse().unwrap(),
                        NewMember {
                            task: task(n),
                            branch: format!("agents/{name}/task-{n}").parse().unwrap(),
                            worktree: owner
                                .parts
                                .store
                                .home()
                                .worktree_dir(&repo(), &task(n))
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
}

fn bindings(bus: &BusTeam) -> BTreeMap<String, TaskId> {
    bus.members
        .iter()
        .map(|(name, member)| (name.to_string(), member.task.clone()))
        .collect()
}

fn traded_bindings() -> BTreeMap<String, TaskId> {
    BTreeMap::from([("claude-1".to_owned(), task(2)), ("claude-2".to_owned(), task(1))])
}

/// A due coordinator whose previous holder session has finished.
fn shift_state() -> State {
    let mut state = pair_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(1),
            agent_core::state::NewRun {
                id: crate::fixtures::run(1),
                at: at(0),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    let mut lead = state.find_task_mut(&task(1)).unwrap().1;
    lead.transition(TaskStatus::Running).unwrap();
    lead.end_run(at(1), agent_core::state::RunEnd::Stopped).unwrap();
    lead.transition(TaskStatus::Queued).unwrap();
    state
}

fn crossed_state(pending: bool) -> State {
    let mut state = pair_state();
    state.trade_team_tasks(&team_id(0), &task(1), &task(2), at(1)).unwrap();
    if pending {
        state.record_pending_team_replace(team_id(0), "claude-1".parse().unwrap(), "claude-2".parse().unwrap());
    }
    state
}

/// Gives queued runs real scratch git repositories and only the existing fake CLI.
fn prepare(daemon: &Daemon) {
    for n in [1, 2] {
        let worktree = daemon.scenario(n, "hold");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "Start"],
        ] {
            let result = std::process::Command::new("git")
                .current_dir(&worktree)
                .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
        }
    }
}

#[tokio::test]
async fn a_shift_trades_the_bus_records_of_both_tasks() {
    let daemon = Daemon::new(&shift_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), at(7200))
        .await
        .unwrap();
    let bus = owner.parts.bus.team_get(&team_id(0)).await.unwrap();
    assert_eq!(bindings(&bus), traded_bindings());
    assert_eq!(bus.lead, Some("claude-2".parse().unwrap()));
}

#[tokio::test]
async fn a_message_to_the_new_lead_wakes_the_coordinators_task() {
    let daemon = Daemon::new(&shift_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), at(7200))
        .await
        .unwrap();
    let wake = daemon.home.root().join("wake");
    std::fs::write(
        &wake,
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$2\" > \"$(dirname \"$0\")/woken\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&wake, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Fixture setup only: acknowledge the earlier announcements before installing the wake recorder.
    let path = owner.parts.bus.bus_dir().join("state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["cursors"][format!("claude-2/{}", team_id(0))] = serde_json::json!(i64::MAX);
    state["teams"][team_id(0).as_str()]["wake_cmd"] = serde_json::json!(wake);
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    owner
        .parts
        .bus
        .team_set(&team_id(0), &"claude-2".parse().unwrap(), MemberState::Sleeping)
        .await
        .unwrap();
    // Reset the cursor to the current tail, so the new direct message is unread.
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let log = std::fs::read_to_string(owner.parts.bus.bus_dir().join("messages.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    state["cursors"][format!("claude-2/{}", team_id(0))] = last["id"].clone();
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    owner
        .parts
        .bus
        .send(
            &"claude-1".parse().unwrap(),
            &Recipient::Agent("claude-2".parse().unwrap()),
            &Outgoing::Chat {
                text: "continue coordinating".to_owned(),
            },
        )
        .await
        .unwrap();
    let woken = daemon.home.root().join("woken");
    let actual = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match tokio::fs::read_to_string(&woken).await {
                Ok(text) if !text.is_empty() => break text,
                Ok(_) => tokio::task::yield_now().await,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => tokio::task::yield_now().await,
                Err(error) => panic!("wake output: {error}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(actual, format!("{}\n", task(1)));
}

#[tokio::test]
async fn startup_uncrosses_records_left_by_an_older_daemon() {
    let daemon = Daemon::new(&crossed_state(false), Some(agentbus_binary()));
    prepare(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner.recover().await.unwrap();
    let bus = owner.parts.bus.team_get(&team_id(0)).await.unwrap();
    assert_eq!(bindings(&bus), traded_bindings());
    assert_eq!(owner.parts.state.pending_team_replaces().len(), 0);
    owner.start_queued().await.unwrap();
    let started = owner.in_flight.contains(&task(1));
    owner.stop_runs().await.unwrap();
    assert!(started, "the repaired coordinator must be admitted");
}

#[tokio::test]
async fn crossed_records_are_not_queued_as_legacy_team_replaces() {
    let daemon = Daemon::new(&crossed_state(false), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(
        owner.parts.state.pending_team_replaces().len(),
        0,
        "a trade must not be queued as a legacy team replacement"
    );
    create_bus(&owner).await;
    owner.recover().await.unwrap();
    assert_eq!(owner.parts.state.pending_team_replaces().len(), 0);
}

#[tokio::test]
async fn a_pending_replacement_for_a_trade_is_settled_without_the_bus() {
    let dir = tempfile::tempdir().unwrap();
    let wrapper = dir.path().join("bus");
    std::fs::write(&wrapper, format!("#!/bin/sh\nset -eu\nif [ \"$1\" = team-replace ]; then printf 'called\\n' >> '{}'; exit 6; fi\nexec '{}' \"$@\"\n", dir.path().join("replaced").display(), agentbus_binary().display())).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let daemon = Daemon::new(&crossed_state(true), Some(&wrapper));
    prepare(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner.start_queued().await.unwrap();
    let pending = owner.parts.state.pending_team_replaces().len();
    let started = owner.in_flight.contains(&task(1));
    owner.stop_runs().await.unwrap();
    assert_eq!(pending, 0);
    assert!(
        !dir.path().join("replaced").exists(),
        "a trade must never call team-replace"
    );
    assert!(started, "the coordinator must be admitted");
}

/// A writer owned by the test subscriber, for counting structured warning records.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_replacement_refused_on_every_tick_is_warned_once() {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("bus");
    std::fs::write(&fake, "#!/bin/sh\nexit 6\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = pair_state();
    state.record_pending_team_replace(team_id(0), "old-1".parse().unwrap(), "claude-1".parse().unwrap());
    let daemon = Daemon::new(&state, Some(&fake));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _logged = tracing::subscriber::set_default(subscriber);
    for _ in 0..3 {
        owner.try_pending_team_replaces().await.unwrap();
    }
    let records = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let warnings = records
        .lines()
        .filter(|line| line.contains("event=\"bus_down\"") && line.contains("operation=\"team_replace\""))
        .count();
    assert_eq!(warnings, 1, "{records}");
    assert_eq!(owner.parts.state.pending_team_replaces().len(), 1);
}
/// Supplies the actual trade cause to the exhaustive production-event contract.
pub(crate) async fn record_members_traded(observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>) {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Debug)]
    struct TradeReporter;
    impl agent_runtime::history::Reporter for TradeReporter {
        fn report(&self, problem: &agent_runtime::history::Problem) {
            panic!("unexpected history failure: {problem:?}");
        }
    }
    let daemon = Daemon::new(&shift_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    let path = daemon.home.root().join("trade-history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TradeReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), at(7200))
        .with_subscriber(tracing_subscriber::registry().with(layer))
        .await
        .unwrap();
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let trades: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::MembersTraded)
        .collect();
    assert_eq!(trades.len(), 1);
    let event = trades[0];
    assert_eq!(event.level(), LogLevel::Info);
    assert_eq!(event.team(), Some(&team_id(0)));
    assert_eq!(event.fields().get("a"), Some(&serde_json::json!("claude-1")));
    assert_eq!(event.fields().get("b"), Some(&serde_json::json!("claude-2")));
    observed.insert(LogEvent::MembersTraded);
}

#[tokio::test]
async fn records_are_repaired_even_when_the_bus_already_has_the_new_lead() {
    let daemon = Daemon::new(&shift_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), at(7200))
        .await
        .unwrap();
    owner
        .parts
        .bus
        .team_trade(&team_id(0), &"claude-1".parse().unwrap(), &"claude-2".parse().unwrap())
        .await
        .unwrap();
    owner.sync_shift_bus(&team_id(0)).await.unwrap();
    let bus = owner.parts.bus.team_get(&team_id(0)).await.unwrap();
    assert_eq!(bindings(&bus), traded_bindings());
    assert_eq!(bus.lead, Some("claude-2".parse().unwrap()));
}

/// Refuses only trades while the fixture's refusal marker exists.
fn refusing_trade_bus(dir: &std::path::Path) -> std::path::PathBuf {
    let wrapper = dir.join("bus");
    std::fs::write(dir.join("refuse"), "refuse trades").unwrap();
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nset -eu\nif [ \"$1\" = team-trade ] && [ -f '{}' ]; then exit 6; fi\nexec '{}' \"$@\"\n",
            dir.join("refuse").display(),
            agentbus_binary().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[tokio::test]
async fn a_refused_shift_trade_is_retried_before_claiming_the_lead() {
    let dir = tempfile::tempdir().unwrap();
    let wrapper = refusing_trade_bus(dir.path());
    let daemon = Daemon::new(&shift_state(), Some(&wrapper));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    owner
        .execute_team_shift(&team_id(0), &task(1), &"claude-2".parse().unwrap(), at(7200))
        .await
        .unwrap();
    let refused = owner.parts.bus.team_get(&team_id(0)).await.unwrap();
    assert_eq!(refused.lead, Some("claude-1".parse().unwrap()));
    std::fs::remove_file(dir.path().join("refuse")).unwrap();
    owner.sync_shift_bus(&team_id(0)).await.unwrap();
    let repaired = owner.parts.bus.team_get(&team_id(0)).await.unwrap();
    assert_eq!(bindings(&repaired), traded_bindings());
    assert_eq!(repaired.lead, Some("claude-2".parse().unwrap()));
}

#[tokio::test]
async fn startup_continues_and_warns_when_a_trade_is_refused() {
    use tracing::instrument::WithSubscriber;
    let dir = tempfile::tempdir().unwrap();
    let wrapper = refusing_trade_bus(dir.path());
    let daemon = Daemon::new(&crossed_state(false), Some(&wrapper));
    prepare(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    create_bus(&owner).await;
    let logs = Logs::default();
    let output = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || output.clone())
        .finish();
    owner.recover().with_subscriber(subscriber).await.unwrap();
    owner.start_queued().await.unwrap();
    let started = owner.in_flight.contains(&task(1));
    owner.stop_runs().await.unwrap();
    assert!(started, "a refused startup repair must not stop admission");
    let records = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        records
            .lines()
            .filter(|line| line.contains("event=\"bus_down\"") && line.contains("operation=\"team_trade\""))
            .count(),
        1,
        "{records}"
    );
}

/// A solo team never has a team on the bus, so the startup repair has nothing to trade for it and must not take the
/// bus's "no team" for a failure (#452).
#[tokio::test]
async fn startup_does_not_warn_about_the_bus_records_of_a_solo_team() {
    use tracing::instrument::WithSubscriber;
    let daemon = Daemon::new(&crate::fixtures::solo_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let logs = Logs::default();
    let output = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || output.clone())
        .finish();
    owner.recover().with_subscriber(subscriber).await.unwrap();
    let records = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        records
            .lines()
            .filter(|line| line.contains("event=\"bus_down\"") && line.contains("operation=\"team_trade\""))
            .count(),
        0,
        "{records}"
    );
}
