//! Unit tests for round status lines, expecting `started` and `since` timestamps in `YYYY-MM-DD HH:MM <zone>`.

use std::num::NonZeroU32;
use std::path::Path;
use std::str::FromStr;
use time::UtcOffset;

use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, RunEndRecord, RunStart, RunWhy};
use agent_core::history::{
    EventRecord, HistoryEvent, ItemText, MaxTextBytes, Record, RoundOpening, RoundSubject, TeamStart,
};
use agent_core::ids::{BranchName, RunId, TaskId};
use agent_core::kinds::{CliKind, Tier};
use agent_core::protocol::{Command, Frame, Reply, Response, RoundDetail, StatusRequest, Target};
use agent_core::state::RunEnd;
use agent_core::state::{ItemPhase, MergeMode, PrNumber, RoundEnd, State};
use agent_core::status::TaskStatus;
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;

use super::super::{render_with, status_active, status_running};
use super::*;
use crate::fixtures::{at, task, team_id, team_state};
use crate::testing::{Answer, FakeDaemon};

/// Warsaw in winter: an hour ahead of UTC.
fn warsaw() -> UtcOffset {
    UtcOffset::from_hms(1, 0, 0).unwrap()
}

fn round_id(n: u32) -> RoundId {
    format!("round-20261111-1530{n:02}-q1w2").parse().unwrap()
}

/// The sample team with the round 1 for item 1.1, abandoned 31 seconds after it opened, and the round 2 for item
/// 1.2, which the member works on.
fn rounds_state() -> State {
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(round_id(1), Some("1.1".parse().unwrap()), at(10))
            .unwrap();
        team.open_round(round_id(2), Some("1.2".parse().unwrap()), at(20))
            .unwrap();
        team.item_mut("1.2".parse().unwrap())
            .unwrap()
            .advance(ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/task-20261111-153002-k3x9-1.2".parse().unwrap(),
            })
            .unwrap();
        team.close_round(&round_id(1), at(41), RoundEnd::Abandoned).unwrap();
    }
    state
}

/// The round `n` of [`rounds_state`].
fn round_of(state: &State, n: u32) -> Round {
    state.teams()[0].round(&round_id(n)).unwrap().clone()
}

/// A round opened `opened` seconds after 19:15:00 UTC on 2026-11-11 and closed `length` seconds later.
fn closed_after(opened: u32, length: u32) -> Round {
    let mut state = team_state();
    let mut team = state.team_mut(&team_id(0)).unwrap();
    team.open_round(round_id(1), Some("1.1".parse().unwrap()), at(opened))
        .unwrap();
    team.close_round(&round_id(1), at(opened + length), RoundEnd::Abandoned)
        .unwrap();
    team.round(&round_id(1)).unwrap().clone()
}

// Rule: a round says when it started, as the day and the minute in local time.
#[test]
fn a_round_that_goes_on_says_where_its_work_is_and_when_it_started() {
    let round = round_of(&rounds_state(), 2);

    assert_eq!(
        suffix(&round, Some(RoundWork::PullDraft), Zone::Fixed(warsaw())),
        ", PR draft  started 2026-11-11 20:15"
    );
    assert_eq!(
        suffix(&round, Some(RoundWork::OnlyLocal), Zone::Fixed(UtcOffset::UTC)),
        ", only local  started 2026-11-11 19:15"
    );
    assert_eq!(
        suffix(&round, None, Zone::Fixed(UtcOffset::UTC)),
        "  started 2026-11-11 19:15"
    );
}

#[test]
fn a_round_that_is_closed_says_when_it_started_and_how_long_it_took() {
    let round = round_of(&rounds_state(), 1);

    assert_eq!(
        suffix(&round, None, Zone::Fixed(warsaw())),
        "  started 2026-11-11 20:15, took 31s"
    );
}

// Rule: the day is the local one: a round opened late in the evening in UTC started the next day in Warsaw.
#[test]
fn the_day_a_round_started_is_the_local_day() {
    // 23:30:00 UTC.
    let round = closed_after(4 * 3600 + 15 * 60, 60);

    assert_eq!(
        suffix(&round, None, Zone::Fixed(UtcOffset::UTC)),
        "  started 2026-11-11 23:30, took 1m"
    );
    assert_eq!(
        suffix(&round, None, Zone::Fixed(warsaw())),
        "  started 2026-11-12 00:30, took 1m"
    );
}

#[test]
fn how_long_a_round_took_is_told_in_days_hours_and_minutes_or_in_seconds_under_a_minute() {
    let cases: [(u64, &str); 9] = [
        (0, "0s"),
        (59, "59s"),
        (60, "1m"),
        (3599, "59m"),
        (3600, "1h 00m"),
        (10_860, "3h 01m"),
        (86_399, "23h 59m"),
        (86_400, "1d 00h 00m"),
        (97_260, "1d 03h 01m"),
    ];

    for (seconds, text) in cases {
        assert_eq!(took(seconds), text, "{seconds}");
    }
}

#[test]
fn what_is_said_of_a_round_follows_its_line() {
    let teams = vec![TeamSummary::from(&rounds_state().teams()[0])];

    let text = render_with(&teams, &|_| None, &|round| format!(" <{}>", round.id()));

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[1..3],
        [
            "  round-20261111-153001-q1w2  item 1.1  closed, abandoned <round-20261111-153001-q1w2>",
            "  round-20261111-153002-q1w2  item 1.2  open <round-20261111-153002-q1w2>",
        ]
    );
}

// ---- with a daemon and a history -------------------------------------------------------------------------------------

/// The home in `dir`.
fn home(dir: &Path) -> Home {
    Home::new(&AbsolutePath::from_str(dir.to_str().unwrap()).unwrap())
}

/// A daemon that lists the team of `state` and shows its rounds.
fn daemon(dir: &Path, state: &State) -> FakeDaemon {
    let team = state.teams()[0].clone();
    FakeDaemon::serve(&dir.join("agent.sock"), move |request| {
        let reply = match &request.command {
            Command::Status(_) => Reply::Teams {
                teams: vec![TeamSummary::from(&team)],
            },
            Command::Show(show) => {
                let Target::Round(id) = &show.target else {
                    panic!("only rounds are shown: {show:?}");
                };
                Reply::Round {
                    round: Box::new(RoundDetail::new(&team, team.round(id).unwrap(), Vec::new())),
                }
            }
            other => panic!("the status asks for teams and rounds only: {other:?}"),
        };
        Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
        ])
    })
}

/// Writes a history into the home in `dir` that knows the round 2 of [`rounds_state`] and `events` of it.
fn history(dir: &Path, events: Vec<HistoryEvent>) {
    let mut records = vec![
        Record::Team(Box::new(TeamStart {
            team: team_id(0),
            at: at(0),
            repo: "team-agents".to_owned(),
            base_branch: "main".parse().unwrap(),
            merge: MergeMode::Autopilot,
            task_list: "The list.".to_owned(),
            plan: Vec::new(),
        })),
        Record::Round(Box::new(RoundOpening {
            round: round_id(2),
            team: team_id(0),
            at: at(20),
            subject: RoundSubject::Item(ItemText {
                item: "1.2".parse().unwrap(),
                title: "The second item".to_owned(),
                description: "Do it.".to_owned(),
                expected_result: None,
                checks: None,
            }),
        })),
    ];
    records.extend(events.into_iter().map(|event| {
        Record::Event(Box::new(EventRecord {
            at: at(30),
            team: team_id(0),
            rounds: vec![round_id(2)],
            event,
        }))
    }));
    let mut database = HistoryDb::open(&home(dir).history_file(), MaxTextBytes::default()).unwrap();
    database.write(&records).unwrap();
}

/// Writes the runs `(run, role, start, end)` of the round 2 of [`rounds_state`] into the history in `dir`, after
/// [`history`] wrote the round.
fn runs(dir: &Path, runs: &[(&str, Role, &str, &str)]) {
    let mut records = Vec::new();
    for (run, role, start, end) in runs {
        let run = RunId::from_str(run).unwrap();
        records.push(Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: team_id(0),
            task: TaskId::from_str("task-20261111-153001-k3x9").unwrap(),
            at: start.parse().unwrap(),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: *role,
            rounds: vec![round_id(2)],
            why: RunWhy::FirstRun,
            prompt: String::new(),
            worktree: AbsolutePath::from_str("/home/you/agents/worktrees/example/one").unwrap(),
            branch: BranchName::from_str("agents/claude-1/task-20261111-153001-k3x9-1.2").unwrap(),
            session: None,
        })));
        records.push(Record::RunEnd(Box::new(RunEndRecord {
            run,
            at: end.parse().unwrap(),
            end: RunEnd::Stopped,
            final_message: None,
        })));
    }
    let mut database = HistoryDb::open(&home(dir).history_file(), MaxTextBytes::default()).unwrap();
    database.write(&records).unwrap();
}

fn pull_opened() -> HistoryEvent {
    HistoryEvent::PullOpened {
        number: PrNumber::new(NonZeroU32::new(7).unwrap()),
        branch: "agents/claude-1/task-20261111-153002-k3x9-1.2".parse().unwrap(),
        head: "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
        title: "Item 1.2".to_owned(),
        body: "What and why.".to_owned(),
    }
}

/// What `agent status --running` writes for [`rounds_state`] in the home in `dir`, and the commands the daemon was sent.
async fn running(dir: &Path) -> (String, Vec<Command>) {
    let daemon = daemon(dir, &rounds_state());
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    status_running(
        &mut connection,
        &Activity::new(home(dir), Zone::Fixed(warsaw())),
        &mut out,
    )
    .await
    .unwrap();

    let commands = daemon.requests().into_iter().map(|request| request.command).collect();
    (String::from_utf8(out).unwrap(), commands)
}

// Rule: the draft the harness opens before its checks is told from the history; the state does not keep it.
#[tokio::test]
async fn a_round_whose_pull_request_was_opened_and_is_not_ready_is_a_draft() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), vec![pull_opened()]);

    let (text, commands) = running(dir.path()).await;

    assert_eq!(
        text,
        "\
team-20261111-153000-t5m8  team-agents  autopilot  1 pending, 1 in progress, 0 in review, 0 approved, 0 done
  round-20261111-153002-q1w2  item 1.2  open, PR draft  started 2026-11-11 20:15
  task-20261111-153001-k3x9  coordinator  inv-opus   queued
  task-20261111-153002-k3x9  member       claude-1   queued
  task-20261111-153003-k3x9  worker       glm-1      queued
  task-20261111-153004-k3x9  reviewer     inv-codex  queued
"
    );
    // The daemon is asked for the teams, then for each round that goes on, and for no round that is closed.
    assert_eq!(
        commands,
        [
            Command::Status(StatusRequest { target: None }),
            Command::Show(agent_core::protocol::ShowRequest {
                target: Target::Round(round_id(2)),
            }),
        ]
    );
}

// Rule: an open round's line says how much of its coding run time its workers did, from the runs in the history.
#[tokio::test]
async fn an_open_round_line_says_how_much_of_its_coding_time_workers_did() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), Vec::new());
    runs(
        dir.path(),
        &[
            (
                "run-20261111-190000-aaa1",
                Role::Member,
                "2026-11-11T19:00:00Z",
                "2026-11-11T19:40:00Z",
            ),
            (
                "run-20261111-200000-aaa2",
                Role::Worker,
                "2026-11-11T20:00:00Z",
                "2026-11-11T20:08:00Z",
            ),
        ],
    );

    let (text, _) = running(dir.path()).await;

    assert_eq!(
        text.lines().nth(1),
        Some(
            "  round-20261111-153002-q1w2  item 1.2  open, only local  started 2026-11-11 20:15, workers 8m of 48m (16%)"
        )
    );
}

#[tokio::test]
async fn a_round_with_no_pull_request_in_the_history_is_only_local() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), Vec::new());

    let (text, _) = running(dir.path()).await;

    assert_eq!(
        text.lines().nth(1),
        Some("  round-20261111-153002-q1w2  item 1.2  open, only local  started 2026-11-11 20:15")
    );
}

// Rule: nothing is guessed: without a history the status says that it cannot tell a draft from local work, and why.
#[tokio::test]
async fn without_a_history_the_status_says_that_it_cannot_tell_a_draft_from_local_work() {
    let dir = tempfile::tempdir().unwrap();

    let (text, _) = running(dir.path()).await;

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[1],
        "  round-20261111-153002-q1w2  item 1.2  open, only local or PR draft  started 2026-11-11 20:15"
    );
    let last = lines.last().unwrap();
    assert!(
        last.starts_with("the history cannot say whether a draft pull request is open: "),
        "{text}"
    );
    assert!(last.contains("history.db"), "{text}");
}

// Rule: the plain status lists the closed rounds too, with how long they took, and asks the daemon about none of them.
#[tokio::test]
async fn the_status_of_every_team_says_how_long_its_closed_rounds_took() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), Vec::new());
    let daemon = daemon(dir.path(), &rounds_state());
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    status_active(
        &mut connection,
        None,
        &Activity::new(home(dir.path()), Zone::Fixed(warsaw())),
        &mut out,
    )
    .await
    .unwrap();

    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text.lines().collect::<Vec<_>>()[1..3],
        [
            "  round-20261111-153001-q1w2  item 1.1  closed, abandoned  started 2026-11-11 20:15, took 31s",
            "  round-20261111-153002-q1w2  item 1.2  open, only local  started 2026-11-11 20:15",
        ]
    );
    assert_eq!(daemon.requests().len(), 2);
}

// Rule: a team with no round that goes on costs no question to the daemon beyond the list and none to the history.
#[tokio::test]
async fn a_status_with_no_round_that_goes_on_reads_no_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = rounds_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .close_round(&round_id(2), at(50), RoundEnd::Abandoned)
        .unwrap();
    let daemon = daemon(dir.path(), &state);
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    status_active(
        &mut connection,
        None,
        &Activity::new(home(dir.path()), Zone::Fixed(warsaw())),
        &mut out,
    )
    .await
    .unwrap();

    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains("the history cannot say"), "{text}");
    assert_eq!(daemon.requests().len(), 1);
}

#[test]
fn unanswered_opinions_show_the_finding_investigator_assignment_time_and_free_wait() {
    use agent_core::state::{OpinionAttempt, OpinionRequest, OpinionStage, SecondOpinion};
    let state = rounds_state();
    let team = state.team(&team_id(0)).unwrap();
    let mut detail = RoundDetail::new(team, &round_of(&state, 2), Vec::new());
    for (n, stage) in [
        (
            1,
            OpinionStage::Assigned {
                investigator: "inv-cafe".parse().unwrap(),
                task: "task-20261111-153001-k3x9".parse().unwrap(),
            },
        ),
        (2, OpinionStage::Waiting),
        (
            3,
            OpinionStage::Assigned {
                investigator: "inv-legacy".parse().unwrap(),
                task: "task-20261111-153003-k3x9".parse().unwrap(),
            },
        ),
    ] {
        detail.opinions.insert(
            NonZeroU32::new(n).unwrap(),
            SecondOpinion {
                request: OpinionRequest {
                    pass: NonZeroU32::MIN,
                    head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap(),
                    reason: "café boundary".to_owned().try_into().unwrap(),
                },
                stage,
            },
        );
    }
    detail.opinion_attempts.insert(
        NonZeroU32::MIN,
        vec![OpinionAttempt {
            investigator: "inv-cafe".parse().unwrap(),
            task: "task-20261111-153001-k3x9".parse().unwrap(),
            asked_at: Some(at(10)),
            failure: None,
        }],
    );
    assert_eq!(
        opinion_waits(&detail, Zone::Fixed(warsaw())),
        include_str!("opinions.golden").replace("11-11-2026 20:15", "2026-11-11 20:15")
    );
    detail.opinions.clear();
    assert_eq!(opinion_waits(&detail, Zone::Fixed(warsaw())), "");
    let mut legacy = serde_json::to_value(&detail).unwrap();
    legacy.as_object_mut().unwrap().remove("opinion_attempts");
    assert_eq!(
        serde_json::from_value::<RoundDetail>(legacy)
            .unwrap()
            .opinion_attempts
            .len(),
        0
    );
}

#[tokio::test]
async fn idle_round_lines_and_details_say_what_the_daemon_waits_for() {
    let dir = tempfile::tempdir().unwrap();
    let state = rounds_state();
    let team = state.teams()[0].clone();
    let round = team.round(&round_id(2)).unwrap();
    let mut detail = RoundDetail::new(&team, round, Vec::new());
    detail.waiting = Some("an answer of the human".to_owned());
    let detailed = super::super::render_round(&detail);
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), move |request| {
        let reply = match &request.command {
            Command::Status(_) => Reply::Teams {
                teams: vec![TeamSummary::from(&team)],
            },
            Command::Show(_) => Reply::Round {
                round: Box::new(detail.clone()),
            },
            other => panic!("unexpected status request: {other:?}"),
        };
        Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
        ])
    });
    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();
    status_running(
        &mut connection,
        &Activity::new(home(dir.path()), Zone::Fixed(warsaw())),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.lines()
            .any(|line| line.contains(round_id(2).as_str()) && line.contains("waits for an answer of the human")),
        "{text}"
    );
    assert!(
        detailed
            .lines()
            .any(|line| line.contains(round_id(2).as_str()) && line.contains("waits for an answer of the human")),
        "{detailed}"
    );
}

// Rule: the round's wait line is kept only when the listing and the round agree on the status of its task.
#[tokio::test]
async fn a_round_keeps_its_wait_line_only_when_the_listing_agrees_on_its_task_status() {
    let cases: [(Option<TaskStatus>, TaskStatus, bool); 3] = [
        (Some(TaskStatus::Paused), TaskStatus::Running, false),
        (Some(TaskStatus::Running), TaskStatus::Running, true),
        (None, TaskStatus::Running, true),
    ];
    for (snapshot, listed, keeps) in cases {
        let dir = tempfile::tempdir().unwrap();
        let state = rounds_state();
        let team = state.teams()[0].clone();
        let round = team.round(&round_id(2)).unwrap();
        let mut detail = RoundDetail::new(&team, round, Vec::new());
        detail.waiting = Some("an answer of the human".to_owned());
        if let Some(status) = snapshot {
            detail = detail.with_statuses([(task(2), status)].into_iter().collect());
        }
        let mut listing = TeamSummary::from(&team);
        for member in &mut listing.members {
            if member.task == task(2) {
                member.status = listed;
            }
        }
        let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), move |request| {
            let reply = match &request.command {
                Command::Status(_) => Reply::Teams {
                    teams: vec![listing.clone()],
                },
                Command::Show(_) => Reply::Round {
                    round: Box::new(detail.clone()),
                },
                other => panic!("unexpected status request: {other:?}"),
            };
            Answer::Lines(vec![
                Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
            ])
        });
        let mut connection = Connection::connect(daemon.socket()).await.unwrap();
        let mut out = Vec::new();
        status_running(
            &mut connection,
            &Activity::new(home(dir.path()), Zone::Fixed(warsaw())),
            &mut out,
        )
        .await
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text.lines()
                .any(|line| line.contains(round_id(2).as_str()) && line.contains("waits for an answer of the human")),
            keeps,
            "the listing said {listed:?} and the round {snapshot:?}: {text}"
        );
    }
}

// Rule: an open round's line ends with the workers' share of its coding run time, when it has coding run time.
#[test]
fn an_open_round_line_ends_with_its_worker_time() {
    let round = round_of(&rounds_state(), 2);
    let told = told_with_worker_time(
        &round,
        WorkerTime {
            worker_seconds: 480,
            coding_seconds: 2880,
        },
    );

    assert_eq!(told.of(&round), "  started 2026-11-11 19:15, workers 8m of 48m (16%)");
}

#[test]
fn a_round_without_coding_runs_has_no_worker_time() {
    let round = round_of(&rounds_state(), 2);
    let told = told_with_worker_time(
        &round,
        WorkerTime {
            worker_seconds: 0,
            coding_seconds: 0,
        },
    );

    assert_eq!(told.of(&round), "  started 2026-11-11 19:15");
}

/// What `told` holds for `round` when its runs have the worker time `time`, in UTC.
fn told_with_worker_time(round: &Round, time: WorkerTime) -> Told {
    Told {
        tasks: HashSet::new(),
        waiting: HashMap::new(),
        works: HashMap::new(),
        opinions: HashMap::new(),
        zone: Zone::Fixed(UtcOffset::UTC),
        unread: None,
        runs_unread: None,
        worker_time: HashMap::from([(round.id().clone(), time)]),
        stages: HashMap::new(),
    }
}

/// Removes `table` from the history of `dir`, so that every read of that table fails; the foreign keys are off for
/// the drop, because a table that other tables refer to cannot be dropped otherwise.
fn drop_table(dir: &Path, table: &str) {
    let connection = rusqlite::Connection::open(home(dir).history_file()).unwrap();
    connection
        .execute_batch(&format!("PRAGMA foreign_keys = OFF; DROP TABLE {table};"))
        .unwrap();
}

/// Moves the end of every run of `dir` to 18:00 UTC on the day of the test runs, before their start at 19:00: the
/// writer refuses such a run, so the record is changed in the database, where the reader finds it.
fn end_every_run_before_its_start(dir: &Path) {
    let connection = rusqlite::Connection::open(home(dir).history_file()).unwrap();
    connection
        .execute("UPDATE run_ends SET at = '2026-11-11T18:00:00Z'", [])
        .unwrap();
}

// Rule: a history that cannot be read adds nothing for the worker time: the line that says why the draft cannot be
// told is the only one, and it is told once.
#[tokio::test]
async fn an_unreadable_history_adds_no_worker_time_line() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), Vec::new());
    runs(
        dir.path(),
        &[(
            "run-20261111-190000-aaa1",
            Role::Member,
            "2026-11-11T19:00:00Z",
            "2026-11-11T19:40:00Z",
        )],
    );
    drop_table(dir.path(), "history_records");

    end_every_run_before_its_start(dir.path());

    let (text, _) = running(dir.path()).await;

    assert_eq!(
        text.matches("the history cannot say whether a draft pull request is open: ")
            .count(),
        1
    );
    assert!(!text.contains("worker time is left out"));
}

// Rule: runs that cannot be read are told once, naming their round; the draft of the round still reads, so its line is
// not touched. The end of the run is moved before its start in the run's own table and in the ledger, which the draft
// reads without checking the order.
#[tokio::test]
async fn unreadable_runs_name_their_round_once_and_leave_the_draft_line_out() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), Vec::new());
    runs(
        dir.path(),
        &[(
            "run-20261111-190000-aaa1",
            Role::Member,
            "2026-11-11T19:00:00Z",
            "2026-11-11T19:40:00Z",
        )],
    );
    let connection = rusqlite::Connection::open(home(dir.path()).history_file()).unwrap();
    connection
        .execute_batch(
            "UPDATE run_ends SET at = '2026-11-11T18:00:00Z'; \
             UPDATE history_records SET at = '2026-11-11T18:00:00Z' WHERE kind = 'run_end';",
        )
        .unwrap();

    let (text, _) = running(dir.path()).await;

    assert_eq!(
        text.matches("the runs of round round-20261111-153002-q1w2 cannot be read, so its worker time is left out: ")
            .count(),
        1
    );
    assert!(!text.contains("the history cannot say whether a draft pull request is open"));
}

/// The round 2 of [`rounds_state`] with stage records that hold an old and a new result for the same check, and a
/// result for another stage.
fn round_with_stage_records() -> RoundDetail {
    let state = rounds_state();
    let team = state.teams()[0].clone();
    let round = team.round(&round_id(2)).unwrap();
    let detail = RoundDetail::new(&team, round, Vec::new());
    let mut wire = serde_json::to_value(&detail).unwrap();
    wire["stages"] = serde_json::json!([
        {
            "stage": "before_pr_merged",
            "check": "build-pdf",
            "commit": "1111111111111111111111111111111111111111",
            "outcome": "failed",
            "exit_code": 1,
            "log": "/home/you/agents/tasks/one/stage-1.log",
            "finished_at": "2026-11-11T19:15:10Z"
        },
        {
            "stage": "before_pr_merged",
            "check": "build-pdf",
            "commit": "2222222222222222222222222222222222222222",
            "outcome": "passed",
            "exit_code": 0,
            "log": "/home/you/agents/tasks/one/stage-2.log",
            "finished_at": "2026-11-11T19:15:20Z"
        },
        {
            "stage": "after_pr_merged",
            "check": "site",
            "commit": "2222222222222222222222222222222222222222",
            "outcome": "timed_out",
            "exit_code": null,
            "log": "/home/you/agents/tasks/one/stage-3.log",
            "finished_at": "2026-11-11T19:15:15Z"
        }
    ]);
    serde_json::from_value(wire).unwrap()
}

#[tokio::test]
async fn a_round_lists_the_newest_result_of_each_stage_check() {
    let detail = round_with_stage_records();
    let rendered = super::super::render_round(&detail);
    let stages = "stages: before_pr_merged build-pdf passed at 2222222, after_pr_merged site timed_out at 2222222";
    assert!(rendered.lines().any(|line| line == format!("  {stages}")), "{rendered}");
    assert!(!rendered.contains("1111111"), "{rendered}");

    let dir = tempfile::tempdir().unwrap();
    let state = rounds_state();
    let team = state.teams()[0].clone();
    let shown = detail.clone();
    let path = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        use agent_core::protocol::Request;

        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let reply = match &request.command {
                Command::Status(_) => Reply::Teams {
                    teams: vec![TeamSummary::from(&team)],
                },
                Command::Show(_) => Reply::Round {
                    round: Box::new(shown.clone()),
                },
                other => panic!("unexpected status request: {other:?}"),
            };
            let response = Frame::Response(Response::ok(request.id, reply))
                .to_line_for(format)
                .unwrap();
            write.write_all(response.as_bytes()).await.unwrap();
            line.clear();
        }
    });
    let mut connection = Connection::connect(&path).await.unwrap();
    let text = super::super::running_text(
        &mut connection,
        &Activity::new(home(dir.path()), Zone::Fixed(warsaw())),
        super::super::Detail::Tasks,
        super::super::VersionsQuery::Include,
    )
    .await
    .unwrap()
    .text;
    assert!(text.lines().any(|line| line == format!("    {stages}")), "{text}");
    drop(connection);
    server.await.unwrap();
}

#[test]
fn a_round_without_stage_records_shows_no_stage_line() {
    let state = rounds_state();
    let team = state.teams()[0].clone();
    let round = team.round(&round_id(2)).unwrap();
    let detail = RoundDetail::new(&team, round, Vec::new());
    let mut wire = serde_json::to_value(&detail).unwrap();
    wire["stages"] = serde_json::json!([]);
    let detail: RoundDetail = serde_json::from_value(wire).unwrap();

    let rendered = super::super::render_round(&detail);
    assert!(!rendered.contains("stages:"), "{rendered}");
    assert!(serde_json::to_value(&detail).unwrap().get("stages").is_none());
}

#[tokio::test]
async fn the_status_of_a_team_lists_the_stage_results_of_a_closed_round() {
    let dir = tempfile::tempdir().unwrap();
    history(dir.path(), Vec::new());
    let state = rounds_state();
    let team = state.teams()[0].clone();
    let closed = team.round(&round_id(1)).unwrap().clone();
    let detail = RoundDetail::new(&team, &closed, Vec::new());
    let mut wire = serde_json::to_value(&detail).unwrap();
    wire["stages"] = serde_json::json!([{
        "stage": "before_pr_merged",
        "check": "build-pdf",
        "commit": "2222222222222222222222222222222222222222",
        "outcome": "passed",
        "exit_code": 0,
        "log": "/home/you/agents/tasks/one/stage-1.log",
        "finished_at": "2026-11-11T19:15:20Z"
    }]);
    let detail: RoundDetail = serde_json::from_value(wire).unwrap();
    let path = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        use agent_core::protocol::Request;

        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let reply = match &request.command {
                Command::Status(_) => Reply::Teams {
                    teams: vec![TeamSummary::from(&team)],
                },
                Command::Show(show) => {
                    let Target::Round(id) = &show.target else {
                        panic!("only rounds are shown: {show:?}");
                    };
                    let shown = if *id == round_id(1) {
                        detail.clone()
                    } else {
                        RoundDetail::new(&team, team.round(id).unwrap(), Vec::new())
                    };
                    Reply::Round { round: Box::new(shown) }
                }
                other => panic!("the status asks for teams and rounds only: {other:?}"),
            };
            let response = Frame::Response(Response::ok(request.id, reply))
                .to_line_for(format)
                .unwrap();
            write.write_all(response.as_bytes()).await.unwrap();
            line.clear();
        }
    });
    let mut connection = Connection::connect(&path).await.unwrap();

    use super::super::{Detail, VersionsQuery, listing_text};
    let shown = listing_text(
        &mut connection,
        None,
        &Activity::new(home(dir.path()), Zone::Fixed(warsaw())),
        Detail::Tasks,
        VersionsQuery::Include,
    )
    .await
    .unwrap();

    let text = shown.text;
    assert!(
        text.lines()
            .any(|line| line == "    stages: before_pr_merged build-pdf passed at 2222222"),
        "{text}"
    );
    drop(connection);
    server.await.unwrap();
}
