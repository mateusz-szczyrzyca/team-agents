//! Pool selection and refresh evidence against real history with a scripted bus boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use agent_core::history::{Cut, MaxTextBytes};
use agent_core::log::{LogEvent, LogRecord};
use agent_core::state::Timestamp;
use agent_runtime::history::{HistoryDb, Store};
use serde_json::json;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, Sinks, pair_state};

/// Structured events captured while a fixture operation is polled.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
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
        fields
            .0
            .insert("level".to_owned(), event.metadata().level().to_string());
        self.0.lock().unwrap().push(fields.0);
    }
}

/// A configured pool and its process-boundary bus responses; no worker CLI is launched.
struct Rig {
    daemon: Daemon,
    owner: Owner,
    _sinks: Sinks,
    events: Events,
}

impl Rig {
    async fn new(last: u32) -> Self {
        let daemon = Daemon::new(&pair_state(), None);
        let bus = daemon.home.root().join("quality-bus");
        std::fs::write(
            &bus,
            r#"#!/bin/sh
cd "$(dirname "$0")"
case "$*" in
 *helper-list*--all*) if test -f fail-ratings; then exit 1; fi; cat ratings.json ;;
 *helper-list*) cat queued.json ;;
 *helper-next*) printf '%s\n' "$*" >> claims; printf 'null\n' ;;
 *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
        let config = config.replace("[tiers]", "[agents.w-poor]\ncli = \"claude\"\n[agents.w-good]\ncli = \"claude\"\n[tiers]\nworkers = [\"w-poor\", \"w-good\"]");
        // Replace the fixture's bus binary without changing any fake CLI behavior.
        let config = config
            .lines()
            .map(|line| {
                if line == "[binaries]" {
                    format!("[binaries]\nagentbus = {:?}", bus.to_str().unwrap())
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(
            daemon.home.config_file(),
            format!("{config}\n[workers]\njudge_last = {last}\n"),
        )
        .unwrap();
        std::fs::write(daemon.home.root().join("ratings.json"), "[]").unwrap();
        std::fs::write(daemon.home.root().join("queued.json"), r#"[{"id":99,"from":"claude-1","from_task":"task-20261122-120000-aaaa","repo":"team-agents","branch":"main","status":"queued"}]"#).unwrap();
        drop(HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap());
        let (owner, sinks) = daemon.bare_owner().await;
        Self {
            daemon,
            owner,
            _sinks: sinks,
            events: Events::default(),
        }
    }

    fn outcomes(&self, worker: &str, outcome: &str, requests: &[u64]) {
        let rows: Vec<_> = requests
            .iter()
            .map(|request| LogRecord {
                at: Timestamp::now(&self.daemon.clock).unwrap(),
                module: "agent::daemon::owner".to_owned(),
                event: LogEvent::WorkerRequestEnded,
                team: None,
                task: None,
                message: "worker result".to_owned(),
                fields: serde_json::from_value(
                    json!({"worker":worker,"request":format!("H{request}"),"outcome":outcome}),
                )
                .unwrap(),
                cut: Cut::default(),
            })
            .collect();
        HistoryDb::open(&self.daemon.home.history_file(), MaxTextBytes::default())
            .unwrap()
            .write_logs(&rows)
            .unwrap();
    }

    fn ratings(&self, verdict: &str, ids: &[u64]) {
        let rows: Vec<_> = ids.iter().map(|id| json!({"id":id,"from":"claude-1","from_task":"task-20261122-120000-aaaa","repo":"team-agents","branch":"main","status":"done","worker":"w-poor","verdict":verdict})).collect();
        std::fs::write(
            self.daemon.home.root().join("ratings.json"),
            serde_json::to_vec(&rows).unwrap(),
        )
        .unwrap();
    }

    async fn pass(&mut self) {
        self.owner
            .serve_pool_requests()
            .with_subscriber(tracing_subscriber::registry().with(self.events.clone()))
            .await
            .unwrap();
    }

    async fn refresh(&mut self) {
        let now = Timestamp::now(&self.daemon.clock).unwrap();
        self.owner
            .refresh_poor_workers(now)
            .with_subscriber(tracing_subscriber::registry().with(self.events.clone()))
            .await;
    }

    fn claims(&self) -> String {
        std::fs::read_to_string(self.daemon.home.root().join("claims")).unwrap()
    }

    fn changes(&self, event: &str) -> Vec<BTreeMap<String, String>> {
        self.events
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.get("event").map(String::as_str) == Some(event))
            .cloned()
            .collect()
    }

    fn advance(&self, seconds: i64) {
        self.daemon.clock.advance(time::Duration::seconds(seconds));
    }
}

#[tokio::test]
async fn a_worker_with_bad_results_is_served_after_the_other() {
    let mut rig = Rig::new(10).await;
    rig.outcomes("w-poor", "returned", &[1, 2, 3, 4]);
    rig.outcomes("w-good", "brought", &[5, 6, 7, 8]);
    rig.pass().await;
    assert!(rig.claims().contains("w-good"));
    let changes = rig.changes("worker_deprioritised");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].get("worker").map(String::as_str), Some("w-poor"));
    assert_eq!(changes[0].get("bad").map(String::as_str), Some("4"));
    assert_eq!(changes[0].get("judged").map(String::as_str), Some("4"));
    assert_eq!(changes[0].get("level").map(String::as_str), Some("INFO"));
}

#[tokio::test]
async fn a_poor_worker_still_gets_work_when_it_is_the_only_free_one() {
    let mut rig = Rig::new(10).await;
    rig.outcomes("w-poor", "again", &[1, 2, 3, 4]);
    rig.owner.serving.insert(
        crate::fixtures::task(4),
        crate::daemon::owner::teams::Served {
            request: agent_runtime::agentbus::RequestId::new(std::num::NonZeroU64::new(7).unwrap()),
            requester: "claude-1".parse().unwrap(),
            requester_task: crate::fixtures::task(1),
            worker: "w-good".parse().unwrap(),
            started: Timestamp::now(&rig.daemon.clock).unwrap(),
            base: None,
        },
    );
    rig.pass().await;
    assert!(rig.claims().contains("w-poor"));
    assert_eq!(rig.changes("worker_deprioritised").len(), 1);
}

#[tokio::test]
async fn discarded_ratings_count_as_bad() {
    for verdict in ["discarded", "corrected"] {
        let mut rig = Rig::new(10).await;
        rig.outcomes("w-poor", "brought", &[1, 2, 3, 4]);
        rig.ratings(verdict, &[1, 2]);
        rig.pass().await;
        assert!(rig.claims().contains("w-good"));
        let changes = rig.changes("worker_deprioritised");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].get("bad").map(String::as_str), Some("2"));
        assert_eq!(changes[0].get("judged").map(String::as_str), Some("4"));
    }
}

#[tokio::test]
async fn the_judgement_is_off_with_judge_last_zero() {
    let mut rig = Rig::new(0).await;
    rig.outcomes("w-poor", "returned", &[1, 2, 3, 4]);
    rig.pass().await;
    assert!(rig.claims().contains("w-poor"));
    assert_eq!(rig.changes("worker_deprioritised"), vec![]);
}

#[tokio::test]
async fn the_poor_workers_are_read_at_most_every_ten_minutes() {
    let mut rig = Rig::new(4).await;
    rig.refresh().await;
    rig.outcomes("w-poor", "returned", &[1, 2, 3, 4]);
    rig.advance(599);
    rig.refresh().await;
    assert_eq!(rig.changes("worker_deprioritised"), vec![]);
    rig.advance(1);
    rig.refresh().await;
    assert_eq!(rig.changes("worker_deprioritised").len(), 1);
    rig.outcomes("w-poor", "brought", &[5, 6, 7, 8]);
    rig.advance(600);
    rig.refresh().await;
    let restored = rig.changes("worker_restored");
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].get("bad").map(String::as_str), Some("0"));
    assert_eq!(restored[0].get("judged").map(String::as_str), Some("4"));
}

#[tokio::test]
async fn used_ratings_and_unconfigured_workers_do_not_make_a_worker_poor() {
    let mut rig = Rig::new(10).await;
    rig.outcomes("w-poor", "brought", &[1, 2, 3, 4]);
    rig.ratings("used", &[1, 2, 3, 4]);
    rig.outcomes("unknown-worker", "returned", &[5, 6, 7, 8]);
    rig.outcomes("w-poor", "conflict", &[9, 10, 11, 12]);
    rig.outcomes("w-poor", "worker_request_requeued", &[13, 14, 15, 16]);
    rig.refresh().await;
    assert_eq!(rig.changes("worker_deprioritised"), vec![]);
}

#[tokio::test]
async fn failed_reads_keep_the_previous_set_and_are_not_retried_until_due() {
    for bus_failure in [true, false] {
        let mut rig = Rig::new(4).await;
        rig.owner
            .pool_dispatch
            .turns
            .set_poor(["w-poor".parse().unwrap()].into());
        if bus_failure {
            std::fs::write(rig.daemon.home.root().join("fail-ratings"), "").unwrap();
        } else {
            std::fs::rename(
                rig.daemon.home.history_file(),
                rig.daemon.home.root().join("saved-history"),
            )
            .unwrap();
        }
        rig.refresh().await;
        let warning = if bus_failure {
            "bus_down"
        } else {
            "history_record_incomplete"
        };
        assert_eq!(rig.changes(warning).len(), 1);
        assert!(rig.owner.pool_dispatch.turns.is_poor(&"w-poor".parse().unwrap()));
        if bus_failure {
            std::fs::remove_file(rig.daemon.home.root().join("fail-ratings")).unwrap();
        } else {
            std::fs::rename(
                rig.daemon.home.root().join("saved-history"),
                rig.daemon.home.history_file(),
            )
            .unwrap();
        }
        rig.advance(599);
        rig.refresh().await;
        assert!(rig.owner.pool_dispatch.turns.is_poor(&"w-poor".parse().unwrap()));
        rig.advance(1);
        rig.refresh().await;
        assert!(!rig.owner.pool_dispatch.turns.is_poor(&"w-poor".parse().unwrap()));
    }
}

/// Supplies both real refresh causes to the exhaustive daemon log test.
pub(in crate::daemon::owner) async fn record_worker_quality_events(observed: &mut BTreeSet<LogEvent>) {
    use agent_core::config::Secrets;
    use agent_core::log::LogLevel;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryLayer, Reader, Setup, TracingReporter};
    let mut rig = Rig::new(4).await;
    let path = rig.daemon.home.root().join("quality-events.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(rig.daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    async {
        rig.outcomes("w-poor", "returned", &[1, 2, 3, 4]);
        rig.owner
            .refresh_poor_workers(Timestamp::now(&rig.daemon.clock).unwrap())
            .await;
        rig.outcomes("w-poor", "report", &[5, 6, 7, 8]);
        rig.advance(600);
        rig.owner
            .refresh_poor_workers(Timestamp::now(&rig.daemon.clock).unwrap())
            .await;
    }
    .with_subscriber(tracing_subscriber::registry().with(layer))
    .await;
    started.writer.close().unwrap();
    for row in Reader::open(&path).unwrap().daemon_logs().unwrap() {
        if ["worker_deprioritised", "worker_restored"].contains(&row.event().as_str()) {
            assert_eq!(row.level(), LogLevel::Info);
            observed.insert(row.event());
        }
    }
}

#[tokio::test]
async fn worker_quality_is_not_refreshed_when_only_running_requests_exist() {
    for history_missing in [false, true] {
        let mut rig = Rig::new(10).await;
        let root = rig.daemon.home.root().to_path_buf();
        std::fs::write(root.join("queued.json"), r#"[{"id":99,"from":"claude-1","from_task":"task-20261122-120000-aaaa","repo":"team-agents","branch":"main","status":"running","worker":"w-poor"}]"#).unwrap();
        std::fs::rename(root.join("quality-bus"), root.join("quality-bus-inner")).unwrap();
        let bus = root.join("quality-bus");
        std::fs::write(
            &bus,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
printf '%s\n' "$*" >> quality-calls || exit 1
exec ./quality-bus-inner "$@"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        if history_missing {
            std::fs::rename(rig.daemon.home.history_file(), root.join("held-history.db")).unwrap();
        }

        rig.pass().await;

        assert_eq!(rig.owner.pool_dispatch.poor_checked, None);
        assert_eq!(rig.changes(LogEvent::HistoryRecordIncomplete.as_str()), Vec::new());
        let calls = std::fs::read_to_string(root.join("quality-calls")).unwrap();
        let rating_reads: Vec<_> = calls.lines().filter(|call| call.contains("--all")).collect();
        assert_eq!(rating_reads, Vec::<&str>::new());
        assert_eq!(calls.lines().count(), 1);
        assert!(calls.contains("helper-list"));
    }
}
