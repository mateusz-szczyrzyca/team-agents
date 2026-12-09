//! Writer-only history for run profile facts, including missing usage and unfinished runs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agent_core::cli::{ActivityEvent, CallOutcome, CallResult, RunUsage};
use agent_core::history::{AgentIdentity, Cut, Record, RunEndRecord, RunStart, RunWhy, Step};
use agent_core::ids::RunId;
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::log::{LogEvent, LogRecord, LogTaskScope};
use agent_core::state::{RunEnd, Timestamp};
use agent_core::status::RunOutcome;
use agent_runtime::history::{HistoryDb, RunUsageRecord, Store};

use super::support::{database, world};

/// Inclusive start of the selected days.
pub(crate) const FROM: &str = "2026-12-01T00:00:00Z";
/// Exclusive end of the selected days.
pub(crate) const TO: &str = "2026-12-04T00:00:00Z";
/// Member task shared by the codex runs.
pub(crate) const MEMBER: &str = "task-20261202-090000-mmmm";

/// Parses the fixture's UTC times.
pub(crate) fn stamp(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// Creates the six run facts candidates through the public writer API.
pub(crate) fn run_facts_history() -> (tempfile::TempDir, PathBuf, HistoryDb) {
    let (dir, path, mut db) = database();
    db.write(&[Record::Team(Box::new(world(0).team))]).unwrap();
    for (n, start, end, how) in [
        (0, "2026-11-30T10:00:00Z", Some("2026-12-01T10:00:00Z"), done()),
        (1, "2026-12-02T10:00:00Z", Some("2026-12-02T10:10:00Z"), done()),
        (
            2,
            "2026-12-02T11:00:00Z",
            Some("2026-12-02T11:05:00Z"),
            RunEnd::NoStatus { exit_code: Some(0) },
        ),
        (
            3,
            "2026-12-02T12:00:00Z",
            Some("2026-12-02T12:30:00Z"),
            RunEnd::RateLimited,
        ),
        (4, "2026-12-02T13:00:00Z", Some("2026-12-02T13:10:00Z"), done()),
        (5, "2026-12-02T14:00:00Z", None, done()),
    ] {
        let run: RunId = format!("run-20261202-100000-r{n}r{n}").parse().unwrap();
        let reviewer = n == 4;
        db.write(&[Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: world(0).team.team,
            task: if reviewer { "task-20261202-090000-rrrr" } else { MEMBER }
                .parse()
                .unwrap(),
            at: stamp(start),
            agent: AgentIdentity {
                name: if reviewer { "claude-1" } else { "codex-1" }.to_owned(),
                tier: Tier::Normal,
                cli: if reviewer { CliKind::Claude } else { CliKind::Codex },
                model: None,
            },
            role: if reviewer { Role::Reviewer } else { Role::Member },
            rounds: vec![],
            why: RunWhy::FirstRun,
            prompt: "Run facts fixture".to_owned(),
            worktree: "/tmp/run-facts".parse().unwrap(),
            branch: "agents/run-facts".parse().unwrap(),
            session: None,
        }))])
        .unwrap();
        if let Some(end) = end {
            db.write(&[Record::RunEnd(Box::new(RunEndRecord {
                run: run.clone(),
                at: stamp(end),
                end: how,
                final_message: None,
            }))])
            .unwrap();
        }
        let usage = match n {
            1 => Some(RunUsage {
                tokens_written: Some(100),
                last_context: Some(1_000),
                ..RunUsage::default()
            }),
            2 => Some(RunUsage {
                tokens_written: Some(300),
                ..RunUsage::default()
            }),
            4 => Some(RunUsage {
                first_context: Some(500),
                last_context: Some(2_000),
                tokens_written: Some(400),
                cost_usd: Some(0.25),
            }),
            _ => None,
        };
        if let Some(usage) = usage {
            db.write_usage(&[RunUsageRecord {
                run: run.clone(),
                usage,
            }])
            .unwrap();
        }
        if n == 1 {
            write_steps(&mut db, &run);
        }
    }
    write_cut(&mut db, MEMBER, "2026-12-02T12:20:00Z");
    (dir, path, db)
}

/// A successful reported run end.
fn done() -> RunEnd {
    RunEnd::Reported {
        outcome: RunOutcome::Done,
    }
}

/// Writes a commit cut for exactly the requested task and timestamp.
pub(crate) fn write_cut(db: &mut HistoryDb, task: &str, at: &str) {
    db.write_logs(&[LogRecord {
        at: stamp(at),
        module: "agent::daemon::owner".to_owned(),
        event: LogEvent::CommitCut,
        team: None,
        task: Some(LogTaskScope::new(task.parse().unwrap(), None)),
        message: "Run cut".to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }])
    .unwrap();
}

/// Commands and their separately recorded results for the first run.
fn write_steps(db: &mut HistoryDb, run: &RunId) {
    // Results occupy their own steps: they count for outcomes, but never as extra calls.
    let mut events = vec![ActivityEvent::Text("working".to_owned())];
    for (call, outcome) in [(2, CallOutcome::Ok), (4, CallOutcome::Ok), (6, CallOutcome::Failed)] {
        events.push(ActivityEvent::Command("cargo check".to_owned()));
        events.push(ActivityEvent::Ended {
            call: call.try_into().unwrap(),
            label: "command: cargo check".to_owned(),
            result: CallResult {
                outcome,
                exit_code: None,
                duration: None,
                failure: None,
            },
        });
    }
    let steps = events
        .into_iter()
        .zip(1_u32..)
        .map(|(event, number)| {
            Record::Step(Box::new(Step {
                run: run.clone(),
                number: number.try_into().unwrap(),
                at: stamp("2026-12-02T10:01:00Z"),
                event,
            }))
        })
        .collect::<Vec<_>>();
    db.write(&steps).unwrap();
}
