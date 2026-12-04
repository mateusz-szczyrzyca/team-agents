//! `agent log --round --show calls`: the outside calls of the round's tasks, and only those.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::history::{
    AgentIdentity, HowChosen, ItemText, MaxTextBytes, PlanEntry, Record, RoundOpening, RoundSubject, RunStart, RunWhy,
    TeamStart,
};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::{MergeMode, Timestamp};
use agent_runtime::history::{HistoryDb, Store};

use super::*;

/// The task of the first run of the round.
const TASK_A: &str = "task-20261111-193001-k3x9";
/// The task of the second run of the round.
const TASK_B: &str = "task-20261111-193002-k3x9";
/// The team of the round.
const TEAM: &str = "team-20261111-193001-t5m8";
/// The round the two runs belong to.
const ROUND: &str = "round-20261111-193001-q1w2";

/// `seconds` after 19:30:00 UTC on 2026-11-11, in the stored RFC 3339 form.
fn at(seconds: i64) -> String {
    let start: Timestamp = "2026-11-11T19:30:00Z".parse().unwrap();
    Timestamp::from_utc(start.as_utc() + time::Duration::seconds(seconds))
        .unwrap()
        .to_string()
}

/// The start of a run of `task`, numbered `n`, in the round.
fn run_start(team: &TeamId, round: &RoundId, n: u32, task: &str) -> Record {
    Record::Run(Box::new(RunStart {
        run: format!("run-20261111-1930{n:02}-r7q2").parse::<RunId>().unwrap(),
        team: team.clone(),
        task: task.parse::<TaskId>().unwrap(),
        at: at_time(i64::from(n) * 10),
        agent: AgentIdentity {
            name: format!("dev-{n}").parse().unwrap(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Member,
        rounds: vec![round.clone()],
        why: RunWhy::Item {
            item: "1.1".parse().unwrap(),
        },
        prompt: "prompt".to_owned(),
        worktree: "/work/tree".parse().unwrap(),
        branch: "agents/dev-1/1".parse().unwrap(),
        session: None,
    }))
}

/// [`at`] as the timestamp type the records take.
fn at_time(seconds: i64) -> Timestamp {
    at(seconds).parse().unwrap()
}

/// A home whose history has the round, and one run of each of two tasks in it.
fn home_with_round() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let team: TeamId = TEAM.parse().unwrap();
    let round: RoundId = ROUND.parse().unwrap();
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at: at_time(0),
            repo: "demo".to_owned(),
            base_branch: "main".parse().unwrap(),
            merge: MergeMode::Autopilot,
            task_list: "Build.\n".to_owned(),
            plan: vec![PlanEntry {
                agent: "dev-1".parse().unwrap(),
                position: std::num::NonZeroU32::new(1).unwrap(),
                role: Role::Solo,
                how: HowChosen::Named,
            }],
        })),
        Record::Round(Box::new(RoundOpening {
            round: round.clone(),
            team: team.clone(),
            at: at_time(1),
            subject: RoundSubject::Item(ItemText {
                item: "1.1".parse().unwrap(),
                title: "Item 1".to_owned(),
                description: "Do the thing.".to_owned(),
                expected_result: None,
                checks: None,
            }),
        })),
        run_start(&team, &round, 1, TASK_A),
        run_start(&team, &round, 2, TASK_B),
    ];
    let mut db = HistoryDb::open(&home.join("history.db"), MaxTextBytes::default()).unwrap();
    db.write(&records).unwrap();
    (dir, home)
}

/// Writes one call of `task` at `when` into the history of `home`.
fn insert_call(home: &Path, task: &str, when: &str, operation: &str) {
    let connection = rusqlite::Connection::open(home.join("history.db")).unwrap();
    connection
        .execute(
            "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
             stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git',?2,'[\"fetch\"]',NULL,NULL,?3,NULL,1,0,'ok','',0,'',0)",
            rusqlite::params![when, operation, task],
        )
        .unwrap();
}

/// Runs `agent` with `args` in the home and returns its status, standard output and standard error.
fn agent(home: &Path, args: &[&str]) -> (ExitCode, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_in(
        &Environment::new(Some(OsString::from(home))),
        std::iter::once("agent").chain(args.iter().copied()),
        &mut out,
        &mut err,
    )
    .unwrap();
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn show_calls_of_a_round_prints_only_the_calls_of_its_tasks() {
    let (_dir, home) = home_with_round();
    insert_call(&home, TASK_A, &at(15), "fetch");
    insert_call(&home, TASK_B, &at(16), "push");
    insert_call(&home, "task-20261111-193001-zzzz", &at(17), "other");
    let (code, out, err) = agent(&home, &["log", "--round", ROUND, "--show", "calls", "--json"]);
    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    let operations: Vec<String> = out
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["operation"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(operations, ["fetch", "push"]);
}

/// Writes the record that closes [`ROUND`] at `seconds` after the start, as the history stores it.
fn close_round(home: &Path, seconds: i64) {
    let connection = rusqlite::Connection::open(home.join("history.db")).unwrap();
    let payload = format!(r#"{{"event":"round_closed","round":"{ROUND}","end":"merged"}}"#);
    connection
        .execute(
            "INSERT INTO history_records(kind,key,at,team,payload,cut) VALUES('round_closed',?1,?2,?3,?4,'')",
            rusqlite::params![ROUND, at(seconds), TEAM, payload],
        )
        .unwrap();
}

/// Writes one call of `task` at `when` whose arguments are the JSON array `args`.
fn insert_call_with_args(home: &Path, task: &str, when: &str, operation: &str, args: &str) {
    let connection = rusqlite::Connection::open(home.join("history.db")).unwrap();
    connection
        .execute(
            "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
             stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git',?2,?3,NULL,NULL,?4,NULL,1,0,'ok','',0,'',0)",
            rusqlite::params![when, operation, args, task],
        )
        .unwrap();
}

/// The operations of the calls `agent log --round` prints as JSON lines, oldest first.
fn round_operations(home: &Path) -> Vec<String> {
    let (code, out, err) = agent(home, &["log", "--round", ROUND, "--show", "calls", "--json"]);
    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    out.lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["operation"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[test]
fn show_calls_of_a_closed_round_end_when_the_round_is_closed() {
    let (_dir, home) = home_with_round();
    insert_call(&home, TASK_A, &at(0), "before");
    insert_call(&home, TASK_A, &at(15), "during");
    insert_call(&home, TASK_B, &at(40), "during-b");
    close_round(&home, 50);
    insert_call(&home, TASK_B, &at(70), "after");
    assert_eq!(round_operations(&home), ["during", "during-b"]);
}

#[test]
fn show_calls_of_an_open_round_have_no_end() {
    let (_dir, home) = home_with_round();
    insert_call(&home, TASK_A, &at(0), "before");
    insert_call(&home, TASK_A, &at(15), "during");
    insert_call(&home, TASK_B, &at(900), "later");
    assert_eq!(round_operations(&home), ["during", "later"]);
}

#[test]
fn show_calls_cut_the_arguments_to_160_characters() {
    let (_dir, home) = home_with_round();
    let long = format!(r#"["{}"]"#, "x".repeat(200));
    insert_call_with_args(&home, TASK_A, &at(15), "fetch", &long);
    let (code, out, err) = agent(&home, &["log", "--round", ROUND, "--show", "calls"]);
    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    let line = out.lines().next().unwrap();
    let args = line.split("ms  ").nth(1).unwrap();
    assert_eq!(args.chars().count(), 160);
}
