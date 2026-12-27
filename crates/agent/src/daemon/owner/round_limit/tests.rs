//! Which round the time limit of a task's run applies to, read from the state.

use std::path::Path;
use std::process::Command as Process;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::config::PublicationMode;
use agent_core::decide::round_limit::RunMark;
use agent_core::ids::{ItemId, RoundId, TaskId};
use agent_core::state::{
    CommitId, Crew, GateOutcome, GateRecord, GateResult, GateTree, ItemPhase, MergeMode, NewRun, RunEnd, State,
    TaskListText, Team, TeamMembers,
};

use super::{OverdueCut, timed_round};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::fixtures::{at, investigator, member, normal, repo, run, task, team_id, worker};

/// The round of the tests.
fn round() -> RoundId {
    "round-20261111-193001-q1w2".parse().unwrap()
}

/// The item of the tests.
fn item() -> ItemId {
    "1.1".parse().unwrap()
}

/// A team whose lead is task 1 (`inv-opus`), its member task 2 (`claude-1`) and its worker task 3, on a task list of the
/// one item 1.1, with its round open at `at(5)`; the item is `phase`. Each task has a run going for the round since
/// `at(10)`.
fn team_on(phase: Option<ItemPhase>) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![member(3, worker("glm-1"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        crew,
    );
    team.open_round(round(), Some(item()), at(5)).unwrap();
    if let Some(phase) = phase {
        team.advance_item(item(), phase).unwrap();
    }
    let mut state = State::new();
    state.insert_team(team).unwrap();
    for n in 1..=3 {
        state
            .begin_run(
                &task(n),
                NewRun {
                    id: run(n),
                    at: at(10),
                    session: None,
                    rounds: vec![round()],
                },
            )
            .unwrap();
    }
    state
}

/// The item in progress with `assignee`.
fn in_progress(assignee: &str) -> ItemPhase {
    ItemPhase::InProgress {
        assignee: assignee.parse().unwrap(),
        branch: format!("agents/{assignee}/task-1.1").parse().unwrap(),
    }
}

#[test]
fn the_round_of_an_item_its_member_works_on_is_timed_from_its_opening() {
    let state = team_on(Some(in_progress("claude-1")));

    let timed = timed_round(&state, &task(2)).expect("the member's round is timed");
    assert_eq!(timed.round, round());
    assert_eq!(timed.item, item());
    assert_eq!(timed.opened_at, at(5));
    assert_eq!(timed.held_since, None);
    assert_eq!(
        timed.runs,
        vec![RunMark {
            started_at: at(10),
            stopped: false,
        }]
    );
}

#[test]
fn an_item_another_agent_works_on_does_not_time_the_task() {
    let state = team_on(Some(in_progress("claude-1")));

    assert_eq!(
        timed_round(&state, &task(1)),
        None,
        "the lead does not work on the item"
    );
}

#[test]
fn a_worker_is_never_timed() {
    let state = team_on(Some(in_progress("glm-1")));

    assert_eq!(timed_round(&state, &task(3)), None);
}

#[test]
fn an_item_not_started_is_not_timed() {
    let state = team_on(None);

    assert_eq!(timed_round(&state, &task(2)), None);
}

#[test]
fn a_closed_round_is_not_timed() {
    let mut state = team_on(Some(in_progress("claude-1")));
    state
        .close_round(&round(), at(20), agent_core::state::RoundEnd::Abandoned)
        .unwrap();

    assert_eq!(timed_round(&state, &task(2)), None);
}

#[test]
fn a_task_with_no_run_going_is_not_timed() {
    let mut state = team_on(Some(in_progress("claude-1")));
    let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
    found.end_run(at(20), RunEnd::Stopped).unwrap();

    assert_eq!(timed_round(&state, &task(2)), None);
}

#[test]
fn a_stopped_run_is_read_for_the_clock() {
    let mut state = team_on(Some(in_progress("claude-1")));
    {
        let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
        found.end_run(at(20), RunEnd::Stopped).unwrap();
    }
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(4),
                at: at(30),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();

    let timed = timed_round(&state, &task(2)).expect("the member's round is timed");
    assert_eq!(
        timed.runs,
        vec![
            RunMark {
                started_at: at(10),
                stopped: true,
            },
            RunMark {
                started_at: at(30),
                stopped: false,
            },
        ]
    );
}

/// The limit of two hours, which the example configuration gives.
const LIMIT: &str = "[limits]\nround_minutes = 120";

/// Whether the daemon cuts the run of the member, task 2, after the clock went `minutes` past the start of the tests,
/// under the configuration `table`; the cut it keeps, if any.
async fn cut_after(minutes: i64, table: &str) -> Option<OverdueCut> {
    let daemon = Daemon::new(&team_on(Some(in_progress("claude-1"))), None);
    daemon.configure(table);
    daemon.clock.advance(time::Duration::minutes(minutes));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.cut_overdue_round(&task(2));
    owner.cut_overdue_round(&task(2));
    owner.overdue_cuts.get(&task(2)).cloned()
}

#[tokio::test]
async fn a_round_over_its_limit_is_cut_with_its_minutes() {
    // The round was opened at 5 s: at 125 min the clock reads 124 whole minutes.
    let cut = cut_after(125, LIMIT).await;

    assert_eq!(
        cut,
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 124,
            limit: 120,
        })
    );
}

#[tokio::test]
async fn a_round_within_its_limit_is_not_cut() {
    assert_eq!(cut_after(120, LIMIT).await, None, "119 whole minutes since the opening");
}

#[tokio::test]
async fn the_limit_of_the_configuration_is_the_one_read() {
    assert_eq!(cut_after(125, "[limits]\nround_minutes = 180").await, None);
    assert_eq!(
        cut_after(181, "[limits]\nround_minutes = 180")
            .await
            .map(|cut| cut.limit),
        Some(180)
    );
}

#[tokio::test]
async fn no_round_is_cut_unless_the_configuration_gives_a_limit() {
    assert_eq!(cut_after(3 * 24 * 60, "").await, None);
}

#[tokio::test]
async fn a_limit_of_zero_never_cuts_a_round() {
    assert_eq!(cut_after(3 * 24 * 60, "[limits]\nround_minutes = 0").await, None);
}

#[tokio::test]
async fn the_lead_of_a_round_its_member_works_on_is_not_cut() {
    let daemon = Daemon::new(&team_on(Some(in_progress("claude-1"))), None);
    daemon.configure(LIMIT);
    daemon.clock.advance(time::Duration::days(1));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.cut_overdue_round(&task(1));
    owner.cut_overdue_round(&task(3));

    assert!(owner.overdue_cuts.is_empty(), "{:?}", owner.overdue_cuts);
}

/// The state of the tests after the member's first run ended stopped at 20 s and a second run began at 1800 s, half an
/// hour in; the first run was the daemon's cut for an order to commit when `commit_cut` holds.
fn member_cut_and_resumed(commit_cut: bool) -> State {
    let mut state = team_on(Some(in_progress("claude-1")));
    {
        let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
        found.end_run(at(20), RunEnd::Stopped).unwrap();
    }
    if commit_cut {
        state.record_commit_cut(task(2), run(2));
    }
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(4),
                at: at(1800),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    state
}

#[test]
fn a_run_the_daemon_cut_for_an_order_to_commit_is_not_read_as_stopped() {
    let state = member_cut_and_resumed(true);

    let timed = timed_round(&state, &task(2)).expect("the member's round is timed");
    assert_eq!(
        timed.runs,
        vec![
            RunMark {
                started_at: at(10),
                stopped: false,
            },
            RunMark {
                started_at: at(1800),
                stopped: false,
            },
        ]
    );
}

/// The cut the daemon keeps for the member, task 2, of `state` when the clock went `minutes` past the start of the
/// tests under a limit of two hours.
async fn cut_of(state: &State, minutes: i64) -> Option<OverdueCut> {
    let daemon = Daemon::new(state, None);
    daemon.configure(LIMIT);
    daemon.clock.advance(time::Duration::minutes(minutes));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.cut_overdue_round(&task(2));
    owner.overdue_cuts.get(&task(2)).cloned()
}

#[tokio::test]
async fn a_cut_for_an_order_to_commit_does_not_start_the_clock_of_the_round_again() {
    // The round was opened at 5 s: at 125 min the clock of the opening reads 124 whole minutes, the run after the cut
    // only 95.
    let cut = cut_of(&member_cut_and_resumed(true), 125).await;

    assert_eq!(
        cut,
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 124,
            limit: 120,
        })
    );
}

#[tokio::test]
async fn a_stop_of_the_human_still_starts_the_clock_of_the_round_again() {
    // The run after the stop began at 30 min: at 125 min it has gone 95 minutes, at 151 min 121.
    assert_eq!(cut_of(&member_cut_and_resumed(false), 125).await, None);
    assert_eq!(
        cut_of(&member_cut_and_resumed(false), 151).await,
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 121,
            limit: 120,
        })
    );
}

/// A member's round opened at zero, with its first run ended at `ended_at`.
fn ended_member_round(ended_at: u32, end: RunEnd) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        crew,
    );
    team.open_round(round(), Some(item()), at(0)).unwrap();
    team.advance_item(item(), in_progress("claude-1")).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    resume_member_round(&mut state, 2, 0);
    let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
    found.end_run(at(ended_at), end).unwrap();
    state
}

/// Starts the member's next run for the same round at a specified second.
fn resume_member_round(state: &mut State, id: u32, started_at: u32) {
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(id),
                at: at(started_at),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
}

#[tokio::test]
async fn a_done_gap_until_a_bus_wake_does_not_count_toward_the_round_limit() {
    use agent_core::decide::round_limit::HumanWait;
    use agent_core::status::RunOutcome;

    let mut state = ended_member_round(
        49 * 60,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    resume_member_round(&mut state, 4, 121 * 60);

    let timed = timed_round(&state, &task(2)).unwrap();
    assert_eq!(
        timed.waits,
        vec![HumanWait {
            asked_at: at(49 * 60),
            answered_at: Some(at(121 * 60))
        }]
    );
    assert_eq!(cut_of(&state, 122).await, None);
}

#[tokio::test]
async fn a_stopped_commit_cut_adds_no_done_wait_and_remains_overdue() {
    let mut state = ended_member_round(49 * 60, RunEnd::Stopped);
    state.record_commit_cut(task(2), run(2));
    resume_member_round(&mut state, 4, 121 * 60);

    assert_eq!(timed_round(&state, &task(2)).unwrap().waits, vec![]);
    assert_eq!(
        cut_of(&state, 122).await,
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 122,
            limit: 120
        })
    );
}

#[tokio::test]
async fn a_done_send_back_leaves_only_the_five_second_gap_out_of_the_clock() {
    use agent_core::decide::round_limit::HumanWait;
    use agent_core::status::RunOutcome;

    let mut state = ended_member_round(
        10 * 60,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    resume_member_round(&mut state, 4, 10 * 60 + 5);

    assert_eq!(
        timed_round(&state, &task(2)).unwrap().waits,
        vec![HumanWait {
            asked_at: at(10 * 60),
            answered_at: Some(at(10 * 60 + 5))
        }]
    );
    assert_eq!(
        cut_of(&state, 125).await,
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 124,
            limit: 120
        })
    );
}

#[tokio::test]
async fn overlapping_human_and_done_waits_are_subtracted_once() {
    use agent_core::state::{AnsweredVia, Question};
    use agent_core::status::RunOutcome;
    use std::num::NonZeroU32;

    let mut state = ended_member_round(
        50 * 60,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    let dir = tempfile::tempdir().unwrap();
    {
        let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
        let number = NonZeroU32::new(1).unwrap();
        found
            .ask_question(Question::new(
                number,
                dir.path().join("questions-1.md").to_str().unwrap().parse().unwrap(),
                at(30 * 60),
            ))
            .unwrap();
        found
            .answer_question(number, at(60 * 60), AnsweredVia::Command, None)
            .unwrap();
    }
    resume_member_round(&mut state, 4, 90 * 60);

    // The union is 30..90 minutes: 60 minutes excluded, not 70.
    assert_eq!(cut_of(&state, 179).await, None);
    assert_eq!(
        cut_of(&state, 180).await,
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 120,
            limit: 120
        })
    );
}

#[test]
fn every_done_run_has_its_own_wait_until_the_next_run() {
    use agent_core::decide::round_limit::HumanWait;
    use agent_core::status::RunOutcome;

    let mut state = ended_member_round(
        600,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    resume_member_round(&mut state, 4, 900);
    {
        let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
        found
            .end_run(
                at(1200),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
    }
    resume_member_round(&mut state, 5, 1800);

    assert_eq!(
        timed_round(&state, &task(2)).unwrap().waits,
        vec![
            HumanWait {
                asked_at: at(600),
                answered_at: Some(at(900))
            },
            HumanWait {
                asked_at: at(1200),
                answered_at: Some(at(1800))
            },
        ]
    );
}

#[test]
fn a_final_done_run_has_an_open_publication_wait() {
    use agent_core::decide::round_limit::HumanWait;
    use agent_core::status::RunOutcome;

    let state = ended_member_round(
        600,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    let found = state.find_task(&task(2)).unwrap();

    assert_eq!(
        super::done_waits(found.member.runs()),
        vec![HumanWait {
            asked_at: at(600),
            answered_at: None
        }]
    );
}

#[test]
fn reports_other_than_done_add_no_publication_wait() {
    use agent_core::status::RunOutcome;

    for outcome in [
        RunOutcome::Questions,
        RunOutcome::Failed,
        RunOutcome::Sleeping,
        RunOutcome::Excluded,
    ] {
        let mut state = ended_member_round(600, RunEnd::Reported { outcome });
        resume_member_round(&mut state, 4, 900);

        assert_eq!(timed_round(&state, &task(2)).unwrap().waits, vec![], "{outcome:?}");
    }
}

// ---- a member that reported DONE with a passing gate at its tip ------------------------------------------------

/// What the home of the tests has recorded for the gate of the member's worktree.
enum Gate {
    /// No record.
    None,
    /// A pass at the worktree's head.
    AtHead,
    /// A pass at another commit.
    Elsewhere,
}

/// A commit that is not the head of the member's worktree.
const OTHER_HEAD: &str = "26b65de7e4076596768ca96b48a7f94799c93874";

/// Runs git for the setup and the checks of a test and returns its trimmed output.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Process::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
}

/// The worktree of the member, task 2, as a git repository with one commit out; its head.
fn worktree_head(daemon: &Daemon) -> CommitId {
    let dir = daemon.home.worktree_dir(&repo(), &task(2));
    std::fs::create_dir_all(&dir).unwrap();
    let path: &Path = dir.as_path();
    git(path, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("work"), "work of the member\n").unwrap();
    git(path, &["add", "work"]);
    git(path, &["commit", "-q", "-m", "the member's work"]);
    git(path, &["rev-parse", "HEAD"]).parse().unwrap()
}

/// A record of a gate of the home that passed on a clean tree at `head`.
fn passed_record(daemon: &Daemon, head: CommitId) -> GateRecord {
    GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head,
            finished_at: at(30 * 60),
            outcome: GateOutcome::Passed,
            log: AbsolutePath::from_str(daemon.home.root().join("gate-1.log").to_str().unwrap()).unwrap(),
            check: None,
        },
    }
}

/// Writes `record` as the gate record of the member, task 2.
fn write_gate(daemon: &Daemon, record: &GateRecord) {
    let file = daemon.home.gate_record_file(&task(2));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, serde_json::to_vec(record).unwrap()).unwrap();
}

/// The owner of a home whose member, task 2, ended its first run with `end` at 10 min, whose next run a bus message
/// woke at 30 min, whose worktree has one commit and the gate record `gate` gives (or none), and whose clock reads
/// 150 min: 130 whole minutes of the round's work, 10 over the limit of two hours of the tests. The done wait from
/// 10 min to the wake at 30 min is left out of the clock.
async fn done_member_owner(end: RunEnd, gate: Gate) -> (Daemon, Owner, Sinks) {
    let mut state = ended_member_round(10 * 60, end);
    resume_member_round(&mut state, 4, 30 * 60);
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    std::fs::create_dir_all(daemon.home.task_dir(&task(2))).unwrap();
    let head = worktree_head(&daemon);
    match gate {
        Gate::None => {}
        Gate::AtHead => write_gate(&daemon, &passed_record(&daemon, head)),
        Gate::Elsewhere => write_gate(&daemon, &passed_record(&daemon, OTHER_HEAD.parse().unwrap())),
    }
    daemon.clock.advance(time::Duration::minutes(150));
    let (owner, sinks) = daemon.bare_owner().await;
    (daemon, owner, sinks)
}

#[tokio::test]
async fn a_done_run_with_a_passing_gate_at_the_tip_is_not_cut_when_a_message_wakes_it() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Debug)]
    struct Reporter;
    impl agent_runtime::history::Reporter for Reporter {
        fn report(&self, problem: &agent_runtime::history::Problem) {
            panic!("unexpected history failure: {problem:?}");
        }
    }

    let (daemon, mut owner, _sinks) = done_member_owner(
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        Gate::AtHead,
    )
    .await;
    let path = daemon.home.root().join("done-exempt.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(Reporter),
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
    async {
        owner.time_done_run(&task(2), &[round()]).await;
        owner.cut_overdue_round(&task(2));
    }
    .with_subscriber(tracing_subscriber::registry().with(layer))
    .await;
    started.writer.close().unwrap();

    assert!(owner.done_exempt.contains(&task(2)), "the done task is exempt");
    assert_eq!(owner.overdue_cuts.get(&task(2)), None, "the woken run is not cut");
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let decided = rows
        .iter()
        .filter(|row| row.event() == LogEvent::DecisionTaken)
        .collect::<Vec<_>>();
    assert_eq!(decided.len(), 1, "{rows:?}");
    assert_eq!(
        decided[0].fields().get("decision"),
        Some(&serde_json::json!("round_overdue"))
    );
    let input = decided[0]
        .fields()
        .get("input")
        .and_then(|value| value.as_str())
        .map(|text| serde_json::from_str::<String>(text).unwrap());
    assert_eq!(input, Some(format!("task={}, round={}", task(2), round())));
    let result = decided[0]
        .fields()
        .get("result")
        .and_then(|value| value.as_str())
        .map(|text| serde_json::from_str::<String>(text).unwrap());
    assert_eq!(
        result,
        Some("not timed: DONE with a passing gate at the tip".to_owned())
    );
}

#[tokio::test]
async fn a_gate_at_another_commit_does_not_exempt_the_done_run() {
    use agent_core::status::RunOutcome;

    let (_daemon, mut owner, _sinks) = done_member_owner(
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        Gate::Elsewhere,
    )
    .await;
    owner.time_done_run(&task(2), &[round()]).await;
    owner.cut_overdue_round(&task(2));

    assert!(!owner.done_exempt.contains(&task(2)));
    assert_eq!(
        owner.overdue_cuts.get(&task(2)).cloned(),
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 130,
            limit: 120,
        })
    );
}

#[tokio::test]
async fn a_done_run_without_a_gate_record_is_still_cut() {
    use agent_core::status::RunOutcome;

    let (_daemon, mut owner, _sinks) = done_member_owner(
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        Gate::None,
    )
    .await;
    owner.time_done_run(&task(2), &[round()]).await;
    owner.cut_overdue_round(&task(2));

    assert!(!owner.done_exempt.contains(&task(2)));
    assert_eq!(
        owner.overdue_cuts.get(&task(2)).cloned(),
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 130,
            limit: 120,
        })
    );
}

#[tokio::test]
async fn a_stopped_last_run_with_a_passing_gate_at_the_tip_is_still_cut() {
    let (_daemon, mut owner, _sinks) = done_member_owner(RunEnd::Stopped, Gate::AtHead).await;
    owner.time_done_run(&task(2), &[round()]).await;
    owner.cut_overdue_round(&task(2));

    assert!(!owner.done_exempt.contains(&task(2)));
    // The clock of the round starts at the wake of the stopped run: 120 whole minutes, the limit.
    assert_eq!(
        owner.overdue_cuts.get(&task(2)).cloned(),
        Some(OverdueCut {
            round: round(),
            item: item(),
            minutes: 120,
            limit: 120,
        })
    );
}

#[tokio::test]
async fn starting_the_wake_run_of_a_done_member_with_a_passing_gate_exempts_it() {
    use agent_core::status::{RunOutcome, TaskStatus};

    let state = ended_member_round(
        10 * 60,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    assert_eq!(state.find_task(&task(2)).unwrap().member.status(), TaskStatus::Queued);
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    std::fs::create_dir_all(daemon.home.task_dir(&task(2))).unwrap();
    let head = worktree_head(&daemon);
    write_gate(&daemon, &passed_record(&daemon, head));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.start_queued().await.unwrap();

    assert!(owner.done_exempt.contains(&task(2)), "start() decides the exemption");
}

#[tokio::test]
async fn the_end_of_the_run_takes_a_done_task_out_of_the_exempt_set() {
    use agent_core::status::RunOutcome;

    let (_daemon, mut owner, _sinks) = done_member_owner(
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        Gate::AtHead,
    )
    .await;
    owner.time_done_run(&task(2), &[round()]).await;
    assert!(owner.done_exempt.contains(&task(2)));
    let at = agent_core::state::Timestamp::now(&owner.parts.clock).unwrap();

    owner
        .end_run(&task(2), &team_id(0), at, RunEnd::Stopped, false, None, &mut Vec::new())
        .unwrap();

    assert!(!owner.done_exempt.contains(&task(2)), "the run is over");
}

#[tokio::test]
async fn a_member_under_the_global_sandbox_gets_a_new_session_when_its_lead_writes_there() {
    use agent_core::status::TaskStatus;

    let (_daemon, owner) = cut_member_overdue_edited(
        PublicationMode::Integration,
        "\n[sandbox]\nmode = \"writes\"\n",
        |daemon| {
            set_agent_sandbox(daemon, "claude-1", "off");
        },
    )
    .await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
    assert_eq!(member.overdue_round(), Some(&round()));
}

#[tokio::test]
async fn a_member_with_its_own_sandbox_is_handed_to_a_lead_that_is_not_sandboxed() {
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;

    let (_daemon, owner) = cut_member_overdue_edited(PublicationMode::Integration, "", |daemon| {
        set_agent_sandbox(daemon, "claude-1", "writes");
    })
    .await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    assert_eq!(member.overdue_round(), None);
}

#[tokio::test]
async fn hand_over_overdue_to_lead_sets_idle_round_overdue_and_logs_cause() {
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    use crate::daemon::owner::fixture::LogEvents;

    let mut state = team_on(Some(in_progress("claude-1")));
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(2)).unwrap();
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(20),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 130,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    let rows = logs.named("task_status_changed");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].get("to").map(String::as_str), Some("stopped"));
    assert_eq!(rows[0].get("cause").map(String::as_str), Some("round_overdue"));
}

/// Puts a gate of `task_id` in flight: a gate answer the owner tracks for the task, not yet done.
fn gate_in_flight(owner: &mut Owner, task_id: &TaskId) {
    let handle = owner.gate_answers.spawn(std::future::pending::<()>());
    owner
        .shift_tracking
        .gate_answer_tasks
        .insert(handle.id(), task_id.clone());
}

#[tokio::test]
async fn a_gate_of_the_member_in_flight_stops_the_round_clock() {
    let daemon = Daemon::new(&team_on(Some(in_progress("claude-1"))), None);
    daemon.configure(LIMIT);
    daemon.clock.advance(time::Duration::minutes(130));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    gate_in_flight(&mut owner, &task(2));

    owner.cut_overdue_round(&task(2));

    assert!(owner.overdue_cuts.is_empty(), "{:?}", owner.overdue_cuts);
}

#[tokio::test]
async fn a_gate_span_of_the_member_is_not_counted_toward_the_round_limit() {
    use agent_core::decide::round_limit::HumanWait;

    let daemon = Daemon::new(&team_on(Some(in_progress("claude-1"))), None);
    daemon.configure(LIMIT);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.shift_tracking.gate_spans.insert(
        task(2),
        vec![HumanWait {
            asked_at: at(10 * 60),
            answered_at: Some(at(40 * 60)),
        }],
    );
    // 130 minutes since the opening, 30 of them in the gate: 100 counted.
    daemon.clock.advance(time::Duration::minutes(130));
    owner.cut_overdue_round(&task(2));
    assert!(owner.overdue_cuts.is_empty(), "{:?}", owner.overdue_cuts);

    // 151 minutes, 121 counted.
    daemon.clock.advance(time::Duration::minutes(21));
    owner.cut_overdue_round(&task(2));
    assert!(owner.overdue_cuts.contains_key(&task(2)), "{:?}", owner.overdue_cuts);
}

#[tokio::test]
async fn an_open_question_of_the_lead_is_not_counted_toward_the_round_limit_of_its_member() {
    use agent_core::state::{AnsweredVia, Question};
    use std::num::NonZeroU32;

    let mut state = team_on(Some(in_progress("claude-1")));
    let dir = tempfile::tempdir().unwrap();
    {
        let (_, mut lead) = state.find_task_mut(&task(1)).unwrap();
        let number = NonZeroU32::new(1).unwrap();
        lead.ask_question(Question::new(
            number,
            dir.path().join("questions-1.md").to_str().unwrap().parse().unwrap(),
            at(90 * 60),
        ))
        .unwrap();
        lead.answer_question(number, at(130 * 60), AnsweredVia::Command, None)
            .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    // 130 minutes since the opening, 40 of them waiting for the lead's answer: 90 counted.
    daemon.clock.advance(time::Duration::minutes(130));
    owner.cut_overdue_round(&task(2));
    assert!(owner.overdue_cuts.is_empty(), "{:?}", owner.overdue_cuts);

    // 161 minutes, 121 counted.
    daemon.clock.advance(time::Duration::minutes(31));
    owner.cut_overdue_round(&task(2));
    assert!(owner.overdue_cuts.contains_key(&task(2)), "{:?}", owner.overdue_cuts);
}

#[tokio::test]
async fn a_lead_question_answered_before_the_round_opened_is_not_counted() {
    use agent_core::state::{AnsweredVia, Question};
    use std::num::NonZeroU32;

    let mut state = team_on(Some(in_progress("claude-1")));
    let dir = tempfile::tempdir().unwrap();
    {
        // The round opened at 5 s: the question was asked and answered before it.
        let (_, mut lead) = state.find_task_mut(&task(1)).unwrap();
        let number = NonZeroU32::new(1).unwrap();
        lead.ask_question(Question::new(
            number,
            dir.path().join("questions-1.md").to_str().unwrap().parse().unwrap(),
            at(1),
        ))
        .unwrap();
        lead.answer_question(number, at(4), AnsweredVia::Command, None).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    daemon.clock.advance(time::Duration::minutes(130));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.cut_overdue_round(&task(2));

    assert!(owner.overdue_cuts.contains_key(&task(2)), "{:?}", owner.overdue_cuts);
}

#[tokio::test]
async fn a_solo_task_with_a_gate_in_flight_is_not_cut() {
    use agent_core::state::Crew;

    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new("One item.\n\n1. Work\n[ ] 1.1 Fix\n    Do it.\n".to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(round(), Some(item()), at(5)).unwrap();
        team.item_mut(item()).unwrap().advance(in_progress("claude-1")).unwrap();
    }
    state
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    daemon.clock.advance(time::Duration::minutes(130));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    gate_in_flight(&mut owner, &task(1));

    owner.cut_overdue_round(&task(1));

    assert!(owner.overdue_cuts.is_empty(), "{:?}", owner.overdue_cuts);
}

#[tokio::test]
async fn a_finished_gate_span_is_dropped_once_its_round_is_closed() {
    use agent_core::decide::round_limit::HumanWait;

    let mut state = team_on(Some(in_progress("claude-1")));
    state
        .close_round(&round(), at(20), agent_core::state::RoundEnd::Abandoned)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    daemon.clock.advance(time::Duration::minutes(130));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.shift_tracking.gate_spans.insert(
        task(2),
        vec![HumanWait {
            asked_at: at(10 * 60),
            answered_at: Some(at(40 * 60)),
        }],
    );

    owner.cut_overdue_round(&task(2));

    assert!(
        !owner.shift_tracking.gate_spans.contains_key(&task(2)),
        "a span of a closed round counts for nothing: {:?}",
        owner.shift_tracking.gate_spans
    );
}

/// Cuts the overdue round of task 2 of [`team_on`] in a team of `publication`, its member running, with the configuration
/// `extra` appended; returns the daemon (which keeps the home) and the owner after the cut.
async fn cut_member_overdue(publication: PublicationMode, extra: &str) -> (Daemon, Owner) {
    cut_member_overdue_edited(publication, extra, |_| {}).await
}

/// Sets the sandbox of the agent `agent` of the configuration of `daemon` to `mode`, in its `[agents]` table.
fn set_agent_sandbox(daemon: &Daemon, agent: &str, mode: &str) {
    let path = daemon.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let table = format!("[agents.{agent}]\ncli = \"claude\"\n");
    assert!(config.contains(&table), "{config}");
    let edited = config.replacen(&table, &format!("{table}sandbox = \"{mode}\"\n"), 1);
    std::fs::write(path, edited).unwrap();
}

/// [`cut_member_overdue`] with the configuration edited by `edit` before the owner is made.
async fn cut_member_overdue_edited(
    publication: PublicationMode,
    extra: &str,
    edit: impl FnOnce(&Daemon),
) -> (Daemon, Owner) {
    use agent_core::status::TaskStatus;

    let mut state = team_in(publication);
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.append_config(extra);
    edit(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(2)).unwrap();
    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(20),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 130,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();
    (daemon, owner)
}

#[tokio::test]
async fn an_overdue_member_of_a_per_item_team_gets_one_new_session_of_its_own() {
    use agent_core::status::TaskStatus;

    let (_daemon, owner) = cut_member_overdue(PublicationMode::PerItem, "").await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
    assert_eq!(member.agent().name(), "claude-1");
    assert_eq!(member.overdue_round(), Some(&round()));
}

#[tokio::test]
async fn an_overdue_member_of_an_integration_team_with_a_sandbox_gets_one_new_session_of_its_own() {
    use agent_core::status::TaskStatus;

    let (_daemon, owner) = cut_member_overdue(PublicationMode::Integration, "\n[sandbox]\nmode = \"writes\"\n").await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
    assert_eq!(member.agent().name(), "claude-1");
    assert_eq!(member.overdue_round(), Some(&round()));
}

#[tokio::test]
async fn a_per_item_member_with_a_free_replacement_agent_is_handed_over_to_it() {
    let (_daemon, owner) =
        cut_member_overdue(PublicationMode::PerItem, "\n[replacement]\nagents = [\"claude-2\"]\n").await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.agent().name(), "claude-2");
    assert_eq!(member.overdue_round(), None);
}
#[tokio::test]
async fn the_new_session_of_an_overdue_member_is_briefed_with_its_round_item_and_limit() {
    use agent_core::decide::ladder::Trouble;

    let (_daemon, owner) = cut_member_overdue(PublicationMode::PerItem, "").await;

    let note = owner
        .overdue_note(&task(2), Trouble::RoundOverdue, &round())
        .unwrap()
        .expect("the new session of an overdue round has its reason");
    assert!(note.contains(&format!("round {}", round())), "{note}");
    assert!(note.contains("(item 1.1)"), "{note}");
    assert!(note.contains("went on 130 minutes"), "{note}");
    assert!(note.contains("`[limits] round_minutes = 120`"), "{note}");
}

#[tokio::test]
async fn the_new_session_is_briefed_with_the_minutes_and_the_limit_of_the_cut() {
    use agent_core::decide::ladder::Trouble;

    let (_daemon, owner) = cut_member_overdue(PublicationMode::PerItem, "").await;

    let note = owner
        .overdue_note(&task(2), Trouble::RoundOverdue, &round())
        .unwrap()
        .expect("the new session of an overdue round has its reason");
    assert!(
        note.contains("went on 130 minutes, over `[limits] round_minutes = 120`"),
        "{note}"
    );
}

#[tokio::test]
async fn a_task_begun_by_another_session_after_its_overdue_one_is_not_briefed_as_overdue() {
    use agent_core::decide::ladder::Trouble;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    owner
        .parts
        .state
        .begin_holder_session(&task(2), Trouble::RoundOverdue, at(30))
        .unwrap();

    let note = owner.overdue_note(&task(2), Trouble::RoundOverdue, &round()).unwrap();
    assert_eq!(
        note, None,
        "the session that began after the overdue one is not the overdue session"
    );
}

#[tokio::test]
async fn a_second_overdue_of_the_same_round_gets_no_second_new_session() {
    use agent_core::status::TaskStatus;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    // The new session starts a run of its own, which the second cut ends.
    resume_member_round(&mut owner.parts.state, 7, 35);
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let located = owner.locate(&task(2)).unwrap();
    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(40),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 150,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_ne!(
        member.status(),
        TaskStatus::Queued,
        "the round asks the human, it gets no second session"
    );
    assert_eq!(member.overdue_round(), Some(&round()));
}

#[tokio::test]
async fn the_new_session_of_an_overdue_member_is_logged_as_new_session_and_hands_nothing_over() {
    use crate::daemon::owner::fixture::LogEvents;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (_daemon, owner) = cut_member_overdue(PublicationMode::PerItem, "").await;

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].get("result").map(String::as_str), Some("\"new_session\""));
    assert!(logs.named("task_handed_over").is_empty(), "no hand-over is logged");
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert!(!member.given_to_lead(), "the lead is given nothing for the new session");
    assert_eq!(
        member.renewals().map(agent_core::state::Renewals::used),
        Some(0),
        "the new session is not counted"
    );
    assert!(member.awaits_new_session(), "the new session waits for its run");
}

#[tokio::test]
async fn the_coordinator_of_a_per_item_team_gets_no_new_session_of_its_own() {
    use agent_core::status::TaskStatus;

    let mut state = team_in(PublicationMode::PerItem);
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner
        .hand_over_overdue(
            &task(1),
            &located,
            at(20),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 130,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let coordinator = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(
        coordinator.overdue_round(),
        None,
        "only a member is given a new session"
    );
    assert_ne!(coordinator.status(), TaskStatus::Queued);
}

/// The team of [`team_on`], its item in progress with `claude-1`, with the publication mode `publication`: the team is
/// given it before it is inserted, as a team gets it when it is created.
fn team_in(publication: PublicationMode) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![member(3, worker("glm-1"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        crew,
    );
    team.record_publication(publication);
    team.open_round(round(), Some(item()), at(5)).unwrap();
    team.advance_item(item(), in_progress("claude-1")).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    for n in 1..=3 {
        state
            .begin_run(
                &task(n),
                NewRun {
                    id: run(n),
                    at: at(10),
                    session: None,
                    rounds: vec![round()],
                },
            )
            .unwrap();
    }
    state
}

#[tokio::test]
async fn a_member_of_an_integration_team_whose_investigator_lead_writes_gets_a_new_session_under_the_global_off() {
    use agent_core::status::TaskStatus;

    let (_daemon, owner) = cut_member_overdue_edited(
        PublicationMode::Integration,
        "\n[investigators.inv-opus]\ncli = \"claude\"\nsandbox = \"writes\"\n",
        |_| {},
    )
    .await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
    assert_eq!(member.overdue_round(), Some(&round()));
}

#[tokio::test]
async fn the_overdue_note_is_not_given_for_a_round_other_than_the_one_of_the_session() {
    let (_daemon, owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let other: RoundId = "round-20261111-193001-zz9z".parse().unwrap();

    let note = owner
        .overdue_note(&task(2), agent_core::decide::ladder::Trouble::RoundOverdue, &other)
        .unwrap();

    assert_eq!(note, None);
}

#[tokio::test]
async fn the_next_run_of_an_overdue_member_is_briefed_with_the_round_overdue_text() {
    use crate::daemon::owner::briefing::ReviewFacts;
    use std::sync::Arc;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let worktree = owner.parts.store.home().worktree_dir(&repo(), &task(2));
    crate::recorded_worktree::create(owner.parts.store.home(), &worktree, "fixture\n");

    let gathered = owner
        .briefing_facts(&task(2))
        .await
        .unwrap()
        .expect("the new session of an overdue member is briefed");
    let review = ReviewFacts::default();
    let briefed = gathered.briefed(&review);
    let texts = Arc::clone(&owner.parts.texts);
    let text = briefed
        .draft
        .render_reviewed(&texts, &task(2), "PROMPT", briefed.review, briefed.told)
        .unwrap();

    assert!(
        text.contains("went on 130 minutes, over `[limits] round_minutes = 120`"),
        "{text}"
    );
    assert!(text.contains("This is your one new session for it."), "{text}");
    assert!(text.contains("The round is not given to anyone else."), "{text}");
}

#[tokio::test]
async fn the_new_session_of_an_overdue_member_of_a_sandboxed_integration_team_is_logged_as_new_session() {
    use crate::daemon::owner::fixture::LogEvents;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (_daemon, owner) = cut_member_overdue(PublicationMode::Integration, "\n[sandbox]\nmode = \"writes\"\n").await;

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].get("result").map(String::as_str), Some("\"new_session\""));
    assert!(logs.named("task_handed_over").is_empty(), "no hand-over is logged");
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert!(!member.given_to_lead(), "the lead is given nothing for the new session");
    assert_eq!(
        member.renewals().map(agent_core::state::Renewals::used),
        Some(0),
        "the new session is not counted"
    );
    assert!(member.awaits_new_session(), "the new session waits for its run");
}

#[tokio::test]
async fn overdue_note_is_not_given_for_another_reason() {
    use agent_core::decide::ladder::Trouble;

    let (_daemon, owner) = cut_member_overdue(PublicationMode::PerItem, "").await;

    let note = owner.overdue_note(&task(2), Trouble::NoStatus, &round()).unwrap();
    assert_eq!(note, None);
}

#[tokio::test]
async fn overdue_note_is_not_given_to_a_replacement_taken_over_after_the_cut() {
    use agent_core::decide::ladder::Trouble;

    let (_daemon, owner) =
        cut_member_overdue(PublicationMode::PerItem, "\n[replacement]\nagents = [\"claude-2\"]\n").await;

    let note = owner.overdue_note(&task(2), Trouble::RoundOverdue, &round()).unwrap();
    assert_eq!(note, None);
}

#[tokio::test]
async fn a_solo_task_of_a_per_item_team_gets_no_new_session_of_its_own() {
    use agent_core::state::Crew;
    use agent_core::status::TaskStatus;

    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("One item.\n\n1. Work\n[ ] 1.1 Fix\n    Do it.\n".to_owned()).unwrap(),
        crew,
    );
    team.record_publication(PublicationMode::PerItem);
    team.open_round(round(), Some(item()), at(5)).unwrap();
    team.advance_item(item(), in_progress("claude-1")).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: vec![round()],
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
    let located = owner.locate(&task(1)).unwrap();
    owner
        .hand_over_overdue(
            &task(1),
            &located,
            at(20),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 130,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let solo = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(
        solo.overdue_round(),
        None,
        "only a member of a team is given a new session, a solo task keeps its path"
    );
    assert_ne!(solo.status(), TaskStatus::Queued);
}

#[tokio::test]
async fn the_overdue_note_of_a_round_the_team_does_not_have_is_an_error() {
    use crate::daemon::owner::briefing::BriefingProblem;
    use agent_core::decide::ladder::Trouble;
    use agent_core::state::RoundCut;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let foreign: RoundId = "round-20261111-193001-zz9z".parse().unwrap();
    owner
        .parts
        .state
        .record_overdue_cut(
            &task(2),
            foreign.clone(),
            RoundCut {
                minutes: 130,
                limit: 120,
            },
        )
        .unwrap();

    let result = owner.overdue_note(&task(2), Trouble::RoundOverdue, &foreign);

    assert!(
        matches!(result, Err(BriefingProblem::OverdueRound { ref task, ref round }) if *task == self::task(2) && *round == foreign),
        "a round the team has no record of cannot be briefed: {result:?}"
    );
}

#[tokio::test]
async fn a_second_overdue_of_a_per_item_member_stops_the_task_and_asks_the_human() {
    use crate::daemon::owner::fixture::LogEvents;
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    // The new session starts a run of its own, which the second cut ends.
    resume_member_round(&mut owner.parts.state, 7, 35);
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let located = owner.locate(&task(2)).unwrap();
    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(40),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 150,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    assert!(
        !member.given_to_lead(),
        "the lead is given nothing for the second overdue"
    );

    let text = std::fs::read_to_string(
        daemon
            .home
            .questions_file(&task(2), std::num::NonZeroU32::new(1).unwrap()),
    )
    .unwrap();
    assert!(
        text.contains("went past `[limits] round_minutes = 120` again (150 minutes)"),
        "the question names the minutes and the limit of the second cut: {text}"
    );

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    let last = decisions.last().expect("the second overdue is a decision");
    assert_eq!(
        last.get("result").map(String::as_str),
        Some("\"asked\""),
        "{decisions:?}"
    );
    assert!(logs.named("task_handed_over").is_empty(), "no hand-over is logged");
}

#[tokio::test]
async fn a_first_overdue_of_a_later_round_gets_a_new_session_not_a_question() {
    use crate::daemon::owner::fixture::LogEvents;
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    resume_member_round(&mut owner.parts.state, 7, 35);
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    // A round the member has not had its overdue session in: the first overdue of it is a new session again.
    let later: RoundId = "round-20261112-090000-zz99".parse().unwrap();
    let located = owner.locate(&task(2)).unwrap();
    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(40),
            OverdueCut {
                round: later.clone(),
                item: item(),
                minutes: 150,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
    assert_eq!(member.overdue_round(), Some(&later));
    assert!(
        !daemon
            .home
            .questions_file(&task(2), std::num::NonZeroU32::new(1).unwrap())
            .exists(),
        "a first overdue of a round asks nobody"
    );

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    let last = decisions.last().expect("the overdue cut is a decision");
    assert_eq!(
        last.get("result").map(String::as_str),
        Some("\"new_session\""),
        "{decisions:?}"
    );
}

#[tokio::test]
async fn a_second_overdue_whose_question_cannot_be_written_still_stops_the_task() {
    use crate::daemon::owner::fixture::LogEvents;
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let (notices_tx, mut deliveries) = tokio::sync::mpsc::channel(16);
    owner.parts.notices = notices_tx;
    resume_member_round(&mut owner.parts.state, 7, 35);
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    // The question's file cannot be written: a directory stands where it goes.
    let path = daemon
        .home
        .questions_file(&task(2), std::num::NonZeroU32::new(1).unwrap());
    std::fs::create_dir_all(&path).unwrap();
    let located = owner.locate(&task(2)).unwrap();
    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(40),
            OverdueCut {
                round: round(),
                item: item(),
                minutes: 150,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    assert!(
        !member.given_to_lead(),
        "the lead is given nothing for the second overdue"
    );

    let delivery = deliveries
        .try_recv()
        .expect("the human is told that the question is missing");
    assert_eq!(delivery.subject.task(), Some(&task(2)));
    assert!(
        delivery.notification.body().contains(&path.display().to_string()),
        "the notice names the questions file that cannot be written: {}",
        delivery.notification.body()
    );

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    let last = decisions.last().expect("the second overdue is a decision");
    assert_eq!(
        last.get("result").map(String::as_str),
        Some("\"asked\""),
        "{decisions:?}"
    );
}

#[tokio::test]
async fn an_answer_b_to_the_round_overdue_question_leaves_the_member_stopped() {
    use crate::daemon::owner::fixture::answer;
    use agent_core::protocol::{Client, Command};
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    // The answer is stamped by the clock: it comes after the question was asked.
    daemon.clock.advance(time::Duration::seconds(3600));
    let Command::Answer(request) = answer(2, number.get(), &[(1, "b")]) else {
        panic!("the fixture builds an answer command");
    };
    let taken = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    assert!(taken.is_ok(), "the answer b is taken: {taken:?}");
    let runs = owner.parts.state.find_task(&task(2)).unwrap().member.runs().len();

    owner.start_queued().await.unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    assert_eq!(member.runs().len(), runs, "the pass starts no run");
}

/// Puts the overdue member of [`cut_member_overdue`] through its second overdue in the same round: the question about one
/// more session is written and recorded, and the task is stopped. Returns the question's number.
async fn ask_about_a_second_overdue(
    owner: &mut Owner,
    run_id: u32,
    minutes: u64,
    at_minute: u32,
) -> std::num::NonZeroU32 {
    use agent_core::status::TaskStatus;

    resume_member_round(&mut owner.parts.state, run_id, at_minute - 5);
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let located = owner.locate(&task(2)).unwrap();
    owner
        .hand_over_overdue(
            &task(2),
            &located,
            at(at_minute),
            OverdueCut {
                round: round(),
                item: item(),
                minutes,
                limit: 120,
            },
            Vec::new(),
        )
        .await
        .unwrap();
    owner
        .parts
        .state
        .find_task(&task(2))
        .unwrap()
        .member
        .round_overdue_question()
        .map(agent_core::state::Question::number)
        .expect("the second overdue asks its question of the stopped member")
}

#[tokio::test]
async fn an_answer_a_to_the_round_overdue_question_starts_one_more_session() {
    use crate::daemon::owner::fixture::LogEvents;
    use agent_core::questions::QuestionsFile;
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    let owner_agent = owner.parts.state.find_task(&task(2)).unwrap().member.agent().clone();

    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** a\n").unwrap();
    let (status, cause) = owner
        .after_answer_with_cause(&task(2), &located, number, &file)
        .unwrap();

    assert_eq!(status, TaskStatus::Queued);
    assert_eq!(cause, None);
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.agent(), &owner_agent, "the same agent gets the session");

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    let last = decisions.last().expect("the answer is a decision");
    assert_eq!(
        last.get("result").map(String::as_str),
        Some("\"new_session\""),
        "{decisions:?}"
    );
}

#[tokio::test]
async fn an_unknown_answer_to_the_round_overdue_question_leaves_the_member_stopped() {
    use agent_core::questions::QuestionsFile;
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;

    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** maybe\n").unwrap();
    let (status, cause) = owner
        .after_answer_with_cause(&task(2), &located, number, &file)
        .unwrap();

    assert_eq!(status, TaskStatus::Stopped);
    assert_eq!(cause, Some(IdleCause::Stopped(StopCause::RoundOverdue)));
}

#[tokio::test]
async fn a_third_overdue_after_an_answer_a_asks_again_and_is_not_failed() {
    use crate::daemon::owner::fixture::LogEvents;
    use agent_core::questions::QuestionsFile;
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** a\n").unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .answer_question(number, at(45), agent_core::state::AnsweredVia::SavedFile, None)
        .unwrap();
    let (status, _) = owner
        .after_answer_with_cause(&task(2), &located, number, &file)
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(status)
        .unwrap();

    let third = ask_about_a_second_overdue(&mut owner, 8, 160, 60).await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    assert!(
        daemon.home.questions_file(&task(2), third).exists(),
        "the third overdue writes its question"
    );

    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    let last = decisions.last().expect("the third overdue is a decision");
    assert_eq!(
        last.get("result").map(String::as_str),
        Some("\"asked\""),
        "{decisions:?}"
    );
}

#[tokio::test]
async fn an_answer_a_through_the_answer_request_starts_one_more_session() {
    use crate::daemon::owner::fixture::answer;
    use agent_core::protocol::{Client, Command};
    use agent_core::status::TaskStatus;

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    // The answer is stamped by the clock: it comes after the question was asked.
    daemon.clock.advance(time::Duration::seconds(3600));

    let Command::Answer(request) = answer(2, number.get(), &[(1, "a")]) else {
        panic!("the fixture builds an answer command");
    };
    let taken = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    assert!(
        taken.is_ok(),
        "the answer to the stopped member's question is taken: {taken:?}"
    );
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
}

#[tokio::test]
async fn an_ok_answer_to_the_round_overdue_question_starts_one_more_session() {
    use agent_core::questions::QuestionsFile;
    use agent_core::status::TaskStatus;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .answer_question(number, at(45), agent_core::state::AnsweredVia::SavedFile, None)
        .unwrap();

    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** ok\n").unwrap();
    let (status, cause) = owner
        .after_answer_with_cause(&task(2), &located, number, &file)
        .unwrap();

    assert_eq!(status, TaskStatus::Queued, "ok accepts the recommended option a");
    assert_eq!(cause, None);
}

#[tokio::test]
async fn after_an_answer_a_the_next_briefing_says_the_round_is_overdue() {
    use agent_core::questions::QuestionsFile;
    use agent_core::status::TaskStatus;

    let (_daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .answer_question(number, at(45), agent_core::state::AnsweredVia::SavedFile, None)
        .unwrap();

    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** a\n").unwrap();
    let (status, _) = owner
        .after_answer_with_cause(&task(2), &located, number, &file)
        .unwrap();
    assert_eq!(status, TaskStatus::Queued);

    let note = owner
        .overdue_note(&task(2), agent_core::decide::ladder::Trouble::RoundOverdue, &round())
        .unwrap();
    assert!(
        note.is_some(),
        "the one more session is briefed that its round is overdue"
    );
}

#[tokio::test]
async fn a_saved_answer_a_to_the_round_overdue_question_starts_one_more_session() {
    use agent_core::questions::{QuestionsFile, Verdict};
    use agent_core::status::TaskStatus;

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    // The human saves the answer a in the file the daemon wrote for the question, and marks it done.
    let path = daemon.home.questions_file(&task(2), number);
    let mut file = QuestionsFile::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    file.set_verdict(number, Some(Verdict::from_text("a").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&path, file.render()).unwrap();
    daemon.clock.advance(time::Duration::seconds(3600));
    // The check of a save reads the history of the runs: an empty one, since no run has written the file.
    agent_runtime::history::HistoryDb::open(
        &daemon.home.history_file(),
        agent_core::history::MaxTextBytes::default(),
    )
    .unwrap();

    owner.adopt_open_questions().await.unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued, "the saved answer a is taken");
}

/// [`team_on`] without a run of the member `task(2)`, which therefore has no session to begin.
fn team_on_without_the_run_of_member(phase: Option<ItemPhase>) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![member(3, worker("glm-1"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        crew,
    );
    team.open_round(round(), Some(item()), at(5)).unwrap();
    if let Some(phase) = phase {
        team.advance_item(item(), phase).unwrap();
    }
    let mut state = State::new();
    state.insert_team(team).unwrap();
    for n in [1, 3] {
        state
            .begin_run(
                &task(n),
                NewRun {
                    id: run(n),
                    at: at(10),
                    session: None,
                    rounds: vec![round()],
                },
            )
            .unwrap();
    }
    state
}

#[tokio::test]
async fn an_answer_a_to_a_stopped_member_without_a_run_is_refused_as_unrecorded() {
    use crate::daemon::owner::OwnerError;
    use agent_core::questions::QuestionsFile;
    use agent_core::state::{AnsweredVia, IdleCause, Question, StopCause};
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

    // A stopped member with an answered round-overdue question and no run: the state loader accepts it, and no
    // session of the agent can begin for it, so the answer `a` must fail instead of starting nothing.
    let dir = tempfile::tempdir().unwrap();
    let number = NonZeroU32::new(1).unwrap();
    let mut state = team_on_without_the_run_of_member(Some(in_progress("claude-1")));
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(StopCause::RoundOverdue)));
        let path = dir.path().join("questions-2.md");
        member
            .ask_question(Question::new(number, path.to_str().unwrap().parse().unwrap(), at(1)))
            .unwrap();
        member
            .answer_question(number, at(4), AnsweredVia::SavedFile, None)
            .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 0);

    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** a\n").unwrap();
    let refused = owner.after_answer_with_cause(&task(2), &located, number, &file);

    assert!(matches!(
        refused,
        Err(OwnerError::OverdueRoundUnrecorded { task: refused_task }) if refused_task == task(2)
    ));
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped, "no session is begun");
    assert!(member.renewals().is_none(), "no renewal is recorded");
}

#[tokio::test]
async fn an_answer_a_with_an_overdue_marker_but_no_run_is_refused_as_unrecorded() {
    use crate::daemon::owner::OwnerError;
    use agent_core::decide::ladder::Trouble;
    use agent_core::questions::QuestionsFile;
    use agent_core::state::{AnsweredVia, IdleCause, Question, RoundCut, StopCause};
    use agent_core::status::TaskStatus;
    use std::num::NonZeroU32;

    // A busy hand-over before the first run keeps a renewal with no run, and the round's overdue marker is kept on it.
    // The answer `a` then finds the marker renewable but no run to begin the session after: it must be refused, so
    // the refusal is caused by the missing run alone.
    let dir = tempfile::tempdir().unwrap();
    let number = NonZeroU32::new(1).unwrap();
    let mut state = team_on_without_the_run_of_member(Some(in_progress("claude-1")));
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(StopCause::RoundOverdue)));
        let path = dir.path().join("questions-2.md");
        member
            .ask_question(Question::new(number, path.to_str().unwrap().parse().unwrap(), at(1)))
            .unwrap();
        member
            .answer_question(number, at(4), AnsweredVia::SavedFile, None)
            .unwrap();
    }
    assert!(
        state.begin_holder_session(&task(2), Trouble::Busy, at(2)).unwrap(),
        "a busy hand-over is recorded"
    );
    state
        .record_overdue_cut(
            &task(2),
            round(),
            RoundCut {
                minutes: 130,
                limit: 120,
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.configure(LIMIT);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 0);

    let located = owner.locate(&task(2)).unwrap();
    let file = QuestionsFile::parse("# Questions\n\n## 1. Give one more session?\n**Verdict:** a\n").unwrap();
    let refused = owner.after_answer_with_cause(&task(2), &located, number, &file);

    assert!(matches!(
        refused,
        Err(OwnerError::OverdueRoundUnrecorded { task: refused_task }) if refused_task == task(2)
    ));
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped, "no session is begun");
    assert_eq!(member.runs().len(), 0, "no run is started");
}

#[tokio::test]
async fn a_third_overdue_after_an_answer_a_through_the_answer_request_asks_again() {
    use crate::daemon::owner::fixture::{LogEvents, answer};
    use agent_core::protocol::{Client, Command};
    use agent_core::state::{IdleCause, StopCause};
    use agent_core::status::TaskStatus;
    use tracing_subscriber::layer::SubscriberExt;

    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    let (daemon, mut owner) = cut_member_overdue(PublicationMode::PerItem, "").await;
    let number = ask_about_a_second_overdue(&mut owner, 7, 150, 40).await;
    daemon.clock.advance(time::Duration::seconds(3600));
    let Command::Answer(request) = answer(2, number.get(), &[(1, "a")]) else {
        panic!("the fixture builds an answer command");
    };
    let taken = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    assert!(taken.is_ok(), "the answer a is taken: {taken:?}");

    // The one new session is begun and its overdue marker is kept: a further overdue of the round is the next question.
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Queued);
    assert!(
        member.overdue_session().is_some(),
        "the new session stays the overdue one"
    );

    let third = ask_about_a_second_overdue(&mut owner, 8, 160, 60).await;

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::RoundOverdue)));
    assert!(daemon.home.questions_file(&task(2), third).exists());
    let decisions: Vec<_> = logs
        .named("decision_taken")
        .into_iter()
        .filter(|row| row.get("decision").map(String::as_str) == Some("round_overdue"))
        .collect();
    let results: Vec<_> = decisions.iter().filter_map(|row| row.get("result").cloned()).collect();
    // The first overdue of the round gives its new session, the second asks, the answer gives one more session, and the
    // third asks again.
    assert_eq!(
        results,
        vec![
            "\"new_session\"".to_owned(),
            "\"asked\"".to_owned(),
            "\"new_session\"".to_owned(),
            "\"asked\"".to_owned()
        ],
        "{decisions:?}"
    );
}
