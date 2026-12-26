//! History storage failures must not prevent the fake GitHub round from merging.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use agent_core::cli::{RunMode, SessionId};
use agent_core::config::{AbsolutePath, CliArgs};
use agent_core::history::{HistoryHealth, HistoryState, MaxTextBytes};
use agent_core::ids::RunId;
use agent_core::kinds::CliKind;
use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{Completion, ItemPhase, MergeMode};
use agent_runtime::git::CommitIdentity;
use agent_runtime::history::{HistoryDb, Reader};
use agent_runtime::history::{Problem, Reporter};
use agent_runtime::run::RunJob;

use super::rig::{ONE, PATIENCE, Rig, investigator, normal};

/// How long the stop of a daemon whose history queue is full may take to write that queue.
const DRAIN_PATIENCE: std::time::Duration = std::time::Duration::from_secs(300);

/// An isolated repository with an agent and two approving reviewers.
async fn rig() -> Rig {
    Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await
}

/// Finish a real daemon round, then wait until status exposes the expected asynchronous losses.
async fn merge_and_status(rig: &Rig, minimum_lost: u64) -> HistoryHealth {
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    assert!(matches!(
        state.teams()[0].item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));
    // A merged round does not imply that the independent writer has reached its failing records.
    // Observe the same status as the CLI without flushing history or releasing an injected database lock.
    tokio::time::timeout(PATIENCE, async {
        loop {
            let reply = crate::client::Connection::connect(&rig.home.socket_file())
                .await
                .unwrap()
                .request(Client::Cli, Command::Status(StatusRequest { target: None }))
                .await
                .unwrap();
            if let Reply::Teams { teams } = &reply {
                assert_eq!(teams.len(), 1);
            } else {
                let Reply::Overview { history, teams } = reply else {
                    panic!("{reply:?}")
                };
                assert_eq!(teams.len(), 1);
                if history.lost >= minimum_lost {
                    return history;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("status must report the injected history losses")
}

/// Restore permissions even on assertion failure so the temporary home can be removed.
struct ReadOnlyHistory(std::path::PathBuf);

impl Drop for ReadOnlyHistory {
    fn drop(&mut self) {
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(self.0.join("history.db"), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn read_only_history_storage_leaves_state_writable_and_the_round_merges() {
    let mut rig = rig().await;
    let storage = rig.home.root().join("read-only-history");
    std::fs::create_dir(&storage).unwrap();
    let database = storage.join("history.db");
    drop(HistoryDb::open(&database, MaxTextBytes::default()).unwrap());
    std::os::unix::fs::symlink(&database, rig.home.history_file()).unwrap();
    let restore = ReadOnlyHistory(storage.clone());
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o400)).unwrap();
    std::fs::set_permissions(&storage, std::fs::Permissions::from_mode(0o500)).unwrap();
    let error = std::fs::OpenOptions::new().write(true).open(&database).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    rig.start().await;
    let health = merge_and_status(&rig, 3).await;
    rig.stop().await.unwrap();
    assert!(matches!(health.state, HistoryState::Unavailable { .. }), "{health:?}");
    assert!(health.lost >= 3, "{health:?}");
    drop(restore);
}

#[tokio::test]
async fn failing_step_inserts_are_counted_while_other_records_survive_and_the_round_merges() {
    let mut rig = rig().await;
    rig.start().await;
    let db = rusqlite::Connection::open(rig.home.history_file()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_steps BEFORE INSERT ON steps BEGIN SELECT RAISE(FAIL, 'injected step failure'); END;",
    )
    .unwrap();
    let health = merge_and_status(&rig, 3).await;
    rig.stop().await.unwrap();
    assert_eq!(health.state, HistoryState::Writing);
    assert!(health.lost >= 3, "{health:?}");
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let state = rig.state();
    let runs = reader.runs_of_team(state.teams()[0].id()).unwrap();
    assert_eq!(runs.len(), 3);
    for run in runs {
        assert!(run.end.is_some(), "{run:?}");
        assert_eq!(reader.steps(&run.start.value.run).unwrap(), Vec::new());
    }
}

#[tokio::test]
async fn a_full_history_queue_does_not_prevent_a_round_from_merging() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:burst"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let event =
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"queue pressure\"}]}}\n";
    std::fs::write(scripts.join("burst.jsonl"), event.repeat(12_000)).unwrap();
    std::fs::write(
        scripts.join("burst.sh"),
        r#"set -eu
cat "$AGENTS_HOME/fake-scripts/burst.jsonl"
printf 'queue pressure work\n' > work.txt
git add work.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -qm 'Complete work during history saturation'
"#,
    )
    .unwrap();
    rig.start().await;
    let db = rusqlite::Connection::open(rig.home.history_file()).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let health = merge_and_status(&rig, 1).await;
    // Release the external writer only after the merge, so draining history cannot be required for progress.
    db.execute_batch("ROLLBACK").unwrap();
    // The stop writes the full queue (4096 records, 16 transactions) before the daemon ends. Alone that takes a second; in
    // the one process of the whole suite a batch of 256 took 4-5 s of contended system time, more than one PATIENCE in all.
    rig.stop_within(DRAIN_PATIENCE).await.unwrap();
    assert_eq!(health.state, HistoryState::Writing);
    assert!(health.lost > 0, "{health:?}");
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
    assert_eq!(integrity, "ok");
}

#[tokio::test]
async fn sqlite_full_does_not_prevent_merging_or_the_other_records_surviving() {
    let mut rig = rig().await;
    rig.start().await;
    let db = rusqlite::Connection::open(rig.home.history_file()).unwrap();
    db.execute_batch(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/history-full.sql"
    )))
    .unwrap();
    // This is SQLite's actual FULL code, not a constraint error whose wording resembles disk exhaustion.
    let failure = db
        .execute("INSERT INTO history_fault_full(id) VALUES(NULL)", [])
        .unwrap_err();
    assert!(matches!(failure, rusqlite::Error::SqliteFailure(error, _) if error.code == rusqlite::ErrorCode::DiskFull));
    let health = merge_and_status(&rig, 3).await;
    rig.stop().await.unwrap();
    assert_eq!(health.state, HistoryState::Writing);
    assert!(health.lost >= 3, "{health:?}");
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let runs = reader.runs_of_team(rig.state().teams()[0].id()).unwrap();
    assert_eq!(runs.len(), 3);
    for run in runs {
        assert!(run.end.is_some(), "{run:?}");
        assert_eq!(reader.steps(&run.start.value.run).unwrap(), Vec::new());
    }
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
    assert_eq!(integrity, "ok");
}

#[tokio::test]
async fn records_the_daemon_cannot_build_are_counted_as_lost() {
    use std::num::NonZeroUsize;
    use std::str::FromStr;
    use std::sync::Arc;

    use agent_core::config::AbsolutePath;
    use agent_core::history::Record;
    use agent_core::ids::AgentName;
    use agent_core::protocol::{AgentList, RunRequest};
    use agent_core::state::{Crew, TaskListText, Team};
    use agent_runtime::history::{History, Problem, Reporter, Setup, Store, WriteError};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, member, normal, solo_state, team_id};

    struct Accepting;
    impl Store for Accepting {
        fn write(&mut self, _records: &[Record]) -> Result<(), WriteError> {
            Ok(())
        }
    }

    #[derive(Debug)]
    struct Silent;
    impl Reporter for Silent {
        fn report(&self, _problem: &Problem) {}
    }

    let mut state = solo_state();
    let unconfigured = Team::new(
        team_id(1),
        "unconfigured".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(ONE.to_owned()).unwrap(),
        Crew::solo(member(2, normal("claude-1"))).unwrap(),
    );
    state.insert_team(unconfigured).unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        Accepting,
        Setup {
            reporter: Arc::new(Silent),
            capacity: NonZeroUsize::new(16).unwrap(),
        },
    )
    .unwrap();
    let owner = owner.with_history(started.history.clone());
    let wrong_agents = RunRequest {
        allow_unpushed_base: false,
        repo: "team-agents".parse().unwrap(),
        checkout: AbsolutePath::from_str("/work/example").unwrap(),
        agents: AgentList::try_from(vec!["claude-2".parse::<AgentName>().unwrap()]).unwrap(),
        task_list: TaskListText::new(ONE.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    };

    owner.record_team_start(&wrong_agents, &team_id(1));
    assert_eq!(started.history.health().lost, 1);

    owner.record_team_start(&wrong_agents, &team_id(0));
    assert_eq!(started.history.health().lost, 2);

    owner.record_round(&team_id(0), &"round-20261111-191500-miss".parse().unwrap());
    assert_eq!(started.history.health().lost, 3);

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_fix_pass_whose_event_cannot_be_built_is_counted_as_lost() {
    use std::collections::BTreeMap;
    use std::num::{NonZeroU32, NonZeroUsize};
    use std::str::FromStr;
    use std::sync::Arc;

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs};
    use agent_core::history::{Record, RunWhy};
    use agent_core::ids::RunId;
    use agent_core::kinds::CliKind;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::history::{History, Problem, Reporter, Setup, Store, WriteError};
    use agent_runtime::run::RunJob;

    use crate::daemon::owner::fixture::Daemon;
    use crate::daemon::owner::start::Plan;
    use crate::fixtures::{at, solo_state, task};

    /// Accepts every batch so only records the daemon could not build count as lost.
    struct Accepting;
    impl Store for Accepting {
        fn write(&mut self, _records: &[Record]) -> Result<(), WriteError> {
            Ok(())
        }
    }

    /// Ignores reported problems.
    #[derive(Debug)]
    struct Silent;
    impl Reporter for Silent {
        fn report(&self, _problem: &Problem) {}
    }

    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        Accepting,
        Setup {
            reporter: Arc::new(Silent),
            capacity: NonZeroUsize::new(16).unwrap(),
        },
    )
    .unwrap();
    let owner = owner.with_history(started.history.clone());
    let make_plan = |run_id: &str, addition: Option<String>| Plan {
        run: run_id.parse::<RunId>().unwrap(),
        recorded_session: None,
        addition,
        job: RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task(1),
            run: run_id.parse::<RunId>().unwrap(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::try_from("s".to_owned()).unwrap(),
            },
            prompt: "Fix.".to_owned(),
            working_dir: AbsolutePath::from_str("/work/example").unwrap(),
            identity: CommitIdentity::new("claude-1".to_owned(), "agents@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        },
    };

    owner.record_run_start(
        &task(1),
        &make_plan("run-20261111-193001-f1x1", None),
        &[],
        RunWhy::FixPass {
            number: NonZeroU32::MIN,
        },
        at(10),
    );
    assert_eq!(started.history.health().lost, 1);

    owner.record_run_start(
        &task(1),
        &make_plan("run-20261111-193002-f1x2", Some("findings".to_owned())),
        &[],
        RunWhy::FixPass {
            number: NonZeroU32::MIN,
        },
        at(20),
    );
    assert_eq!(started.history.health().lost, 2);

    started.writer.close().unwrap();
}

#[derive(Debug, Default)]
struct CaptureProblems(Mutex<Vec<Problem>>);

impl Reporter for CaptureProblems {
    fn report(&self, problem: &Problem) {
        self.0.lock().unwrap().push(problem.clone());
    }
}

/// A plan whose fix-pass findings can be withheld without changing anything else.
fn fix_pass_plan(run_id: &str, addition: Option<String>) -> crate::daemon::owner::start::Plan {
    crate::daemon::owner::start::Plan {
        run: run_id.parse::<RunId>().unwrap(),
        recorded_session: None,
        addition,
        job: RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: crate::fixtures::task(1),
            run: run_id.parse::<RunId>().unwrap(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::try_from("s".to_owned()).unwrap(),
            },
            prompt: "Fix.".to_owned(),
            working_dir: AbsolutePath::from_str("/work/example").unwrap(),
            identity: CommitIdentity::new("claude-1".to_owned(), "agents@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        },
    }
}

#[tokio::test]
async fn an_unbuilt_fix_pass_is_counted_under_its_capture_cause_and_told_in_its_round_story() {
    use std::num::{NonZeroU32, NonZeroUsize};

    use agent_core::history::{EventKind, HistoryEvent, LostKind, Record, RunWhy};
    use agent_core::story::{PromptView, Selection, StepView, StoryOptions};
    use agent_runtime::history::{History, Setup};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, solo_state, task};

    let state = solo_state();
    let team = state.teams()[0].id().clone();
    let round = "round-20261111-191500-f1x1".parse().unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let database = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let problems = Arc::new(CaptureProblems::default());
    let concrete = Arc::clone(&problems);
    let reporter: Arc<dyn Reporter> = concrete;
    let started = History::start(
        database,
        Setup {
            reporter,
            capacity: NonZeroUsize::new(16).unwrap(),
        },
    )
    .unwrap();
    let owner = owner.with_history(started.history.clone());

    for (run, addition, at) in [
        ("run-20261111-193001-f1x1", None, at(10)),
        ("run-20261111-193002-f1x2", Some("findings".to_owned()), at(20)),
    ] {
        owner.record_run_start(
            &task(1),
            &fix_pass_plan(run, addition),
            std::slice::from_ref(&round),
            RunWhy::FixPass {
                number: NonZeroU32::MIN,
            },
            at,
        );
    }
    assert_eq!(started.history.health().lost, 2);
    started.writer.close().unwrap();

    let causes: Vec<String> = problems
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|problem| problem.cause.to_string())
        .collect();
    assert_eq!(causes, ["capture_event"]);

    let records = Reader::open(&path).unwrap().round_records(&round).unwrap();
    let losses: Vec<(String, String)> = records
        .iter()
        .filter_map(|stored| match &stored.record {
            Record::Event(event) => match &event.event {
                HistoryEvent::Lost {
                    task: Some(found),
                    what: LostKind::Event(EventKind::FixPassStarted),
                    cause,
                    detail,
                } if *found == task(1) && event.team == team && event.rounds == vec![round.clone()] => {
                    Some((cause.to_string(), detail.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        losses,
        [
            (
                "capture_event".to_owned(),
                "the fix pass has no findings in its plan".to_owned(),
            ),
            (
                "capture_event".to_owned(),
                "no item is in a fix pass for the run's agent".to_owned(),
            ),
        ]
    );

    let story = agent_core::story::render(
        &records,
        &Selection::Round(round),
        StoryOptions {
            prompts: PromptView::Preview,
            steps: StepView::Listed,
        },
    );
    assert_eq!(story.matches("capture_event").count(), 2, "{story}");
    assert!(story.contains("the fix pass has no findings in its plan"), "{story}");
    assert!(
        story.contains("no item is in a fix pass for the run's agent"),
        "{story}"
    );
}
