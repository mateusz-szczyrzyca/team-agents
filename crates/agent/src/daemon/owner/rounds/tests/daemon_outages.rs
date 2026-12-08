//! Startup recovery excludes recorded downtime from a solo task's round budget.
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{ItemPhase, MergeMode, State, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::history::{HistoryLayer, Reader};

use super::rig::{ONE, Rig, investigator, normal};

/// Moves only the round opening and run starts in a saved fixture.
fn age_round(value: &mut serde_json::Value, opened: Timestamp) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                if key == "opened_at" || key == "started_at" {
                    *value = serde_json::json!(opened);
                } else {
                    age_round(value, opened);
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                age_round(value, opened);
            }
        }
        _ => {}
    }
}

/// A stopped test daemon with a running solo task whose round opened 100 minutes ago.
async fn interrupted_round() -> (Rig, agent_core::ids::TaskId, Timestamp) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("claude-2", "hold"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        5,
        false,
    )
    .await;
    rig.pin_turn_limit_clock();
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("\n[limits]\nround_minutes = 60\n[replacement]\nagents = [\"claude-2\"]\n");
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();
    rig.item_where("1.1", "round working", |phase| {
        matches!(phase, ItemPhase::InProgress { .. })
    })
    .await;
    rig.status_is(&task, TaskStatus::Running).await;
    // A restart may end this run immediately; its history parent must already exist.
    let run = rig.state().find_task(&task).unwrap().member.runs()[0].id().clone();
    rig.wait_for("the interrupted run to be persisted", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .run(&run)
            .unwrap()
            .is_some()
    })
    .await;
    rig.kill().await;
    let now = Timestamp::now(&rig.history_test_clock()).unwrap();
    let opened = Timestamp::from_utc(now.as_utc() - time::Duration::minutes(100)).unwrap();
    let mut fixture = serde_json::to_value(rig.state()).unwrap();
    age_round(&mut fixture, opened);
    let state: State = serde_json::from_value(fixture).unwrap();
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    (rig, task, now)
}

/// A socket may exist before the owner finishes startup; a reply proves it entered its loop.
async fn owner_served_request(rig: &Rig) {
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    assert!(
        matches!(reply, Reply::Teams { .. } | Reply::Overview { .. }),
        "{reply:?}"
    );
}

fn logs(rig: &Rig) -> Vec<LogEntry> {
    Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap()
}

#[tokio::test]
async fn daemon_outages_restart_excludes_seventy_minutes_and_records_one_interval_and_log() {
    let (mut rig, task, now) = interrupted_round().await;
    let from = Timestamp::from_utc(now.as_utc() - time::Duration::minutes(70)).unwrap();
    rig.home.write_alive(from).await.unwrap();
    rig.start_with_log_layer(HistoryLayer::deferred(
        LogLevel::Info,
        rig.history_test_clock(),
        agent_core::config::Secrets::default(),
    ))
    .await;
    let state = rig
        .state_where("recovery to resume the task", |state| {
            let member = state.find_task(&task).unwrap().member;
            member.runs().len() >= 2 && member.current_run().is_some()
        })
        .await;
    assert_eq!(state.outages().len(), 1);
    let outage = state.outages()[0];
    assert_eq!(outage.from, from);
    assert!(outage.to >= now);
    // Status requests make the owner complete additional turns after recovery.
    for _ in 0..3 {
        owner_served_request(&rig).await;
    }
    rig.stop().await.unwrap();
    let state = rig.state();
    assert_eq!(state.find_task(&task).unwrap().member.agent().name(), "claude-1");
    assert_eq!(state.find_task(&task).unwrap().member.past_holders().len(), 0);
    let rows = logs(&rig);
    assert_eq!(
        rows.iter()
            .filter(|row| row.event() == LogEvent::TaskHandedOver)
            .count(),
        0
    );
    let outages: Vec<_> = rows
        .iter()
        .filter(|row| row.event().as_str() == "daemon_outage_recorded")
        .collect();
    assert_eq!(outages.len(), 1);
    assert_eq!(outages[0].fields().get("from"), Some(&serde_json::json!(outage.from)));
    assert_eq!(outages[0].fields().get("to"), Some(&serde_json::json!(outage.to)));
    assert_eq!(
        outages[0].fields().get("minutes"),
        Some(&serde_json::json!((outage.to.as_utc() - from.as_utc()).whole_minutes()))
    );
}

#[tokio::test]
async fn daemon_outages_missing_heartbeat_keeps_the_existing_overdue_handover() {
    let (mut rig, task, _) = interrupted_round().await;
    match std::fs::remove_file(rig.home.daemon_alive_file()) {
        Ok(()) => {}
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => panic!("remove heartbeat: {source}"),
    }
    rig.start_with_log_layer(HistoryLayer::deferred(
        LogLevel::Info,
        rig.history_test_clock(),
        agent_core::config::Secrets::default(),
    ))
    .await;
    let state = rig
        .state_where("overdue task handover", |state| {
            state.find_task(&task).unwrap().member.agent().name() == "claude-2"
        })
        .await;
    rig.stop().await.unwrap();
    assert_eq!(state.outages(), &[]);
    let rows = logs(&rig);
    assert_eq!(
        rows.iter()
            .filter(|row| row.event() == LogEvent::TaskHandedOver)
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.event().as_str() == "daemon_outage_recorded")
            .count(),
        0
    );
}

#[tokio::test]
async fn daemon_outages_heartbeat_is_written_at_start_and_refreshed_after_sixty_seconds() {
    let mut rig = Rig::new(&[], 5, false).await;
    rig.pin_turn_limit_clock();
    let before = Timestamp::now(&rig.history_test_clock()).unwrap();
    rig.start().await;
    owner_served_request(&rig).await;
    let first = rig.home.read_alive().await.expect("startup heartbeat");
    assert!(first >= before);
    rig.advance_history_days(1);
    rig.wait_for("periodic heartbeat", || {
        std::fs::read_to_string(rig.home.daemon_alive_file())
            .unwrap()
            .trim()
            .parse::<Timestamp>()
            .unwrap()
            > first
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn daemon_outages_failed_startup_heartbeat_is_retried_by_the_periodic_tick() {
    let mut rig = Rig::new(&[], 5, false).await;
    rig.pin_turn_limit_clock();
    std::fs::create_dir(rig.home.daemon_alive_file()).unwrap();
    rig.start().await;
    owner_served_request(&rig).await;
    std::fs::remove_dir(rig.home.daemon_alive_file()).unwrap();
    rig.wait_for("heartbeat retry", || rig.home.daemon_alive_file().is_file())
        .await;
    rig.stop().await.unwrap();
    assert!(rig.home.read_alive().await.is_some());
}

#[tokio::test]
async fn daemon_outages_future_heartbeat_does_not_record_an_interval() {
    let mut rig = Rig::new(&[], 5, false).await;
    rig.pin_turn_limit_clock();
    let now = Timestamp::now(&rig.history_test_clock()).unwrap();
    let future = Timestamp::from_utc(now.as_utc() + time::Duration::hours(1)).unwrap();
    rig.home.write_alive(future).await.unwrap();
    rig.start().await;
    rig.stop().await.unwrap();
    assert_eq!(rig.state().outages(), &[]);
    assert!(rig.home.read_alive().await.unwrap() < future);
}

/// Records startup downtime through its production cause for exhaustive event coverage.
pub(super) async fn record_daemon_outage(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut rig = Rig::new(&[], 5, false).await;
    rig.pin_turn_limit_clock();
    let now = Timestamp::now(&rig.history_test_clock()).unwrap();
    let from = Timestamp::from_utc(now.as_utc() - time::Duration::minutes(70)).unwrap();
    rig.home.write_alive(from).await.unwrap();
    rig.start_with_log_layer(HistoryLayer::deferred(
        LogLevel::Info,
        rig.history_test_clock(),
        agent_core::config::Secrets::default(),
    ))
    .await;
    owner_served_request(&rig).await;
    rig.stop().await.unwrap();

    let rows = logs(&rig);
    let outages: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::DaemonOutageRecorded)
        .collect();
    assert_eq!(outages.len(), 1);
    let row = outages[0];
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.team(), None);
    assert_eq!(row.rounds(), &[]);
    assert_eq!(row.task(), None);
    assert_eq!(row.run(), None);
    let outage = rig.state().outages()[0];
    assert_eq!(outage.from, from);
    assert_eq!(row.fields().get("from"), Some(&serde_json::json!(outage.from)));
    assert_eq!(row.fields().get("to"), Some(&serde_json::json!(outage.to)));
    assert_eq!(
        row.fields().get("minutes"),
        Some(&serde_json::json!((outage.to.as_utc() - from.as_utc()).whole_minutes()))
    );
    observed.insert(row.event());
}
