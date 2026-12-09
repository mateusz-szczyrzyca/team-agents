//! Writer-only fixture for closed-round model profile facts.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agent_core::history::{
    AgentIdentity, Cut, EventRecord, HistoryEvent, Record, RoundOpening, RoundSubject, RunEndRecord, RunStart, RunWhy,
};
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
use agent_core::state::{RunEnd, Timestamp};
use agent_core::status::RunOutcome;
use agent_runtime::history::{HistoryDb, Store};
use serde_json::{Value, json};

use super::support::{database, world};

/// Inclusive start of the selected days.
pub(crate) const FROM: &str = "2026-12-01T00:00:00Z";
/// Exclusive end of the selected days.
pub(crate) const TO: &str = "2026-12-04T00:00:00Z";
/// Task shared by the member runs.
const MEMBER: &str = "task-20261202-090000-mmmm";
/// Task shared by the coordinator runs.
const LEAD: &str = "task-20261202-090000-cccc";
/// Owning team.
const TEAM: &str = "team-20261202-090000-dddd";

/// Parses the fixture's UTC times.
pub(crate) fn stamp(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// Builds precisely the six rounds used by the profile reader tests.
pub(crate) fn profile_history() -> (tempfile::TempDir, PathBuf, HistoryDb) {
    let (dir, path, mut db) = database();
    let mut team = world(0).team;
    team.team = TEAM.parse().unwrap();
    team.at = stamp("2026-11-30T09:00:00Z");
    db.write(&[Record::Team(Box::new(team))]).unwrap();
    write_rounds(&mut db);
    write_runs(&mut db);
    write_milestones(&mut db);
    write_handovers(&mut db);
    (dir, path, db)
}

/// Writes opening and closing records.
fn write_rounds(db: &mut HistoryDb) {
    for (round, opened, closed) in [
        (
            "round-20261202-100000-aaaa",
            "2026-12-02T10:00:00Z",
            Some(("2026-12-02T13:00:00Z", "merged")),
        ),
        (
            "round-20261202-140000-bbbb",
            "2026-12-02T14:00:00Z",
            Some(("2026-12-02T15:00:00Z", "merged")),
        ),
        ("round-20261202-160000-cccc", "2026-12-02T16:00:00Z", None),
        (
            "round-20261130-100000-dddd",
            "2026-11-30T10:00:00Z",
            Some(("2026-12-01T10:00:00Z", "merged")),
        ),
        (
            "round-20261203-090000-eeee",
            "2026-12-03T09:00:00Z",
            Some(("2026-12-03T11:00:00Z", "merged")),
        ),
        (
            "round-20261203-120000-ffff",
            "2026-12-03T12:00:00Z",
            Some(("2026-12-03T13:00:00Z", "abandoned")),
        ),
    ] {
        db.write(&[Record::Round(Box::new(RoundOpening {
            round: round.parse().unwrap(),
            team: TEAM.parse().unwrap(),
            at: stamp(opened),
            subject: RoundSubject::Brief("Profile item".to_owned()),
        }))])
        .unwrap();
        if let Some((at, end)) = closed {
            event(db, round, at, json!({"event":"round_closed","round":round,"end":end}));
        }
    }
}

/// Writes the linked owner and coordinator runs.
fn write_runs(db: &mut HistoryDb) {
    for (round, run, start, end, role, outcome) in [
        (
            "round-20261202-100000-aaaa",
            "run-20261202-100100-aaaa",
            "2026-12-02T10:01:00Z",
            Some("2026-12-02T10:50:00Z"),
            Role::Member,
            Some(RunOutcome::Done),
        ),
        (
            "round-20261202-100000-aaaa",
            "run-20261202-100030-aaaa",
            "2026-12-02T10:00:30Z",
            Some("2026-12-02T12:55:00Z"),
            Role::Coordinator,
            Some(RunOutcome::Done),
        ),
        (
            "round-20261202-140000-bbbb",
            "run-20261202-140030-bbbb",
            "2026-12-02T14:00:30Z",
            Some("2026-12-02T14:40:00Z"),
            Role::Coordinator,
            Some(RunOutcome::Done),
        ),
        (
            "round-20261202-160000-cccc",
            "run-20261202-160100-cccc",
            "2026-12-02T16:01:00Z",
            None,
            Role::Member,
            None,
        ),
        (
            "round-20261130-100000-dddd",
            "run-20261130-100100-dddd",
            "2026-11-30T10:01:00Z",
            Some("2026-12-01T09:00:00Z"),
            Role::Member,
            Some(RunOutcome::Done),
        ),
        (
            "round-20261203-090000-eeee",
            "run-20261203-090100-eeee",
            "2026-12-03T09:01:00Z",
            Some("2026-12-03T09:30:00Z"),
            Role::Member,
            Some(RunOutcome::Done),
        ),
        (
            "round-20261203-120000-ffff",
            "run-20261203-120100-ffff",
            "2026-12-03T12:01:00Z",
            Some("2026-12-03T12:20:00Z"),
            Role::Member,
            None,
        ),
    ] {
        let coordinator = role == Role::Coordinator;
        db.write(&[Record::Run(Box::new(RunStart {
            run: run.parse().unwrap(),
            team: TEAM.parse::<TeamId>().unwrap(),
            task: if coordinator { LEAD } else { MEMBER }.parse::<TaskId>().unwrap(),
            at: stamp(start),
            agent: AgentIdentity {
                name: if coordinator { "claude-1" } else { "codex-1" }.to_owned(),
                tier: Tier::Normal,
                cli: if coordinator { CliKind::Claude } else { CliKind::Codex },
                model: None,
            },
            role,
            rounds: vec![round.parse::<RoundId>().unwrap()],
            why: RunWhy::FirstRun,
            prompt: "Profile fixture".to_owned(),
            worktree: "/tmp/profile".parse().unwrap(),
            branch: "agents/profile".parse().unwrap(),
            session: None,
        }))])
        .unwrap();
        if let Some(at) = end {
            db.write(&[Record::RunEnd(Box::new(RunEndRecord {
                run: run.parse().unwrap(),
                at: stamp(at),
                end: outcome.map_or(RunEnd::NoStatus { exit_code: Some(0) }, |outcome| RunEnd::Reported {
                    outcome,
                }),
                final_message: None,
            }))])
            .unwrap();
        }
    }
}

/// Writes PR milestones and task problem records.
fn write_milestones(db: &mut HistoryDb) {
    let a = "round-20261202-100000-aaaa";
    for (at, payload) in [
        ("2026-12-02T10:20:00Z", opened()),
        ("2026-12-02T10:50:00Z", json!({"event":"pull_ready","pr":1})),
        (
            "2026-12-02T10:51:00Z",
            json!({"event":"review_asked","pr":1,"pass":1,"head":"1".repeat(40),"reviewer":"reviewer-1","task":LEAD}),
        ),
        (
            "2026-12-02T11:00:00Z",
            json!({"event":"fix_pass_started","pr":1,"pass":1,"of":3,"findings":"Fix this"}),
        ),
        (
            "2026-12-02T12:00:00Z",
            json!({"event":"fix_pass_started","pr":1,"pass":2,"of":3,"findings":"Fix that"}),
        ),
        (
            "2026-12-02T10:30:00Z",
            json!({"event":"question_asked","task":MEMBER,"number":1,"text":"Question"}),
        ),
        (
            "2026-12-02T10:35:00Z",
            json!({"event":"controlled","action":"resume","target":{"task":MEMBER},"by":{"kind":"cli"},"tasks":[MEMBER]}),
        ),
        (
            "2026-12-02T10:50:00Z",
            json!({"event":"checked","pr":1,"head":"1".repeat(40),"issues":["Issue"],"outcome":{"outcome":"allowed"}}),
        ),
        ("2026-12-02T12:30:00Z", json!({"event":"pull_approved","pr":1})),
    ] {
        event(db, a, at, payload);
    }
    for (at, outcome) in [
        ("2026-12-02T10:40:00Z", json!({"kind":"failed","exit_code":1})),
        ("2026-12-02T10:45:00Z", json!({"kind":"passed"})),
    ] {
        event(
            db,
            a,
            at,
            json!({"event":"gate","task":MEMBER,"started_at":at,"record":{
                "tree":"clean","result":{"head":"1".repeat(40),"finished_at":at,"outcome":outcome,"log":"/tmp/gate.log"}
            }}),
        );
    }
    let mut draft = opened();
    draft["number"] = json!(2);
    event(db, "round-20261202-140000-bbbb", "2026-12-02T14:10:00Z", draft);
}

/// Writes handovers inside and outside the round windows.
fn write_handovers(db: &mut HistoryDb) {
    for (at, from, reason) in [
        ("2026-12-03T10:00:00Z", "codex-1", Some("round_overdue")),
        ("2026-12-03T10:30:00Z", "claude-2", Some("shift")),
        ("2026-12-03T11:30:00Z", "codex-1", Some("no_status")),
        ("2026-12-03T12:30:00Z", "codex-1", Some("round_overdue")),
        ("2026-12-03T12:40:00Z", "codex-1", None),
    ] {
        let mut fields = BTreeMap::from([
            ("from".to_owned(), json!(from)),
            (
                "to".to_owned(),
                json!(if from == "claude-2" { "codex-1" } else { "claude-2" }),
            ),
        ]);
        if let Some(reason) = reason {
            fields.insert("reason".to_owned(), json!(reason));
        }
        db.write_logs(&[LogRecord {
            at: stamp(at),
            module: "agent::daemon::owner".to_owned(),
            event: LogEvent::TaskHandedOver,
            team: Some(LogTeamScope::new(TEAM.parse().unwrap(), [])),
            task: Some(LogTaskScope::new(MEMBER.parse().unwrap(), None)),
            message: "Task handed over".to_owned(),
            fields,
            cut: Cut::default(),
        }])
        .unwrap();
    }
}

/// Writes one event linked only to the given round.
fn event(db: &mut HistoryDb, round: &str, at: &str, payload: Value) {
    db.write(&[Record::Event(Box::new(EventRecord {
        at: stamp(at),
        team: TEAM.parse().unwrap(),
        rounds: vec![round.parse().unwrap()],
        event: serde_json::from_value::<HistoryEvent>(payload).unwrap(),
    }))])
    .unwrap();
}

/// A complete draft-opened payload.
fn opened() -> Value {
    json!({"event":"pull_opened","number":1,"branch":"agents/profile","head":"1".repeat(40),"title":"Draft","body":""})
}

#[path = "profile_rounds.rs"]
mod profile_rounds;
