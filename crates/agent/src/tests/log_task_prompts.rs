//! `agent log --task`: the runs of one task in the `--show` views, and the prompts in the rows of a task.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::cli::ActivityEvent;
use agent_core::history::{
    AgentIdentity, HowChosen, ItemText, MaxTextBytes, PlanEntry, Record, RoundOpening, RoundSubject, RunStart, RunWhy,
    Step, TeamStart,
};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::{MergeMode, Timestamp};
use agent_runtime::history::{HistoryDb, Store};

use super::*;

/// The task of the first run, and its prompt.
const TASK_A: &str = "task-20261111-193001-k3x9";
/// The task of the second run, and its prompt.
const TASK_B: &str = "task-20261111-193002-k3x9";
/// The team of both tasks.
const TEAM: &str = "team-20261111-193001-t5m8";

/// `seconds` after 19:30:00 UTC on 2026-11-11.
fn at(seconds: i64) -> Timestamp {
    let start: Timestamp = "2026-11-11T19:30:00Z".parse().unwrap();
    Timestamp::from_utc(start.as_utc() + time::Duration::seconds(seconds)).unwrap()
}

/// The run `n` of `task` by `agent`, with `prompt` and one step.
fn run_of(team: &TeamId, round: &RoundId, n: u32, task: &str, agent: &str, prompt: &str) -> Vec<Record> {
    let run: RunId = format!("run-20261111-1930{n:02}-r7q2").parse().unwrap();
    let task: TaskId = task.parse().unwrap();
    vec![
        Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: team.clone(),
            task,
            at: at(i64::from(n) * 10),
            agent: AgentIdentity {
                name: agent.to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Member,
            rounds: vec![round.clone()],
            why: RunWhy::Item {
                item: "1.1".parse().unwrap(),
            },
            prompt: prompt.to_owned(),
            worktree: "/work/tree".parse().unwrap(),
            branch: "agents/dev-1/1".parse().unwrap(),
            session: None,
        })),
        Record::Step(Box::new(Step {
            run,
            number: std::num::NonZeroU32::new(1).unwrap(),
            at: at(i64::from(n) * 10 + 1),
            event: ActivityEvent::Text(format!("step of run {n}")),
        })),
    ]
}

/// A home with a history of one team and two tasks, one run each: `PROMPT-A` by `dev-1`, `PROMPT-B` by `dev-2`.
fn home_with_two_tasks() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let team: TeamId = TEAM.parse().unwrap();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at: at(0),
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
            at: at(1),
            subject: RoundSubject::Item(ItemText {
                item: "1.1".parse().unwrap(),
                title: "Item 1".to_owned(),
                description: "Do the thing.".to_owned(),
                expected_result: None,
                checks: None,
            }),
        })),
    ];
    records.extend(run_of(&team, &round, 1, TASK_A, "dev-1", "PROMPT-A\nsecond line of A"));
    records.extend(run_of(&team, &round, 2, TASK_B, "dev-2", "PROMPT-B"));
    let mut db = HistoryDb::open(&home.join("history.db"), MaxTextBytes::default()).unwrap();
    db.write(&records).unwrap();
    (dir, home)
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
fn show_prompts_with_task_alone_prints_only_that_task() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(&home, &["log", "--task", TASK_A, "--show", "prompts", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("PROMPT-A"), "{out}");
    assert!(!out.contains("PROMPT-B"), "{out}");
}

#[test]
fn show_prompts_with_team_and_task_prints_only_that_task() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(
        &home,
        &["log", "--team", TEAM, "--task", TASK_B, "--show", "prompts", "--json"],
    );

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("PROMPT-B"), "{out}");
    assert!(!out.contains("PROMPT-A"), "{out}");
}

#[test]
fn show_runs_with_agent_keeps_that_agents_runs() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(
        &home,
        &["log", "--team", TEAM, "--agent", "dev-2", "--show", "runs", "--json"],
    );

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains(TASK_B), "{out}");
    assert!(!out.contains(TASK_A), "{out}");
}

#[test]
fn show_with_an_unknown_task_exits_3() {
    let (_dir, home) = home_with_two_tasks();
    let unknown = "task-20990101-000000-zzzz";

    let (code, out, err) = agent(&home, &["log", "--task", unknown, "--show", "prompts"]);

    assert_eq!((code, out.as_str()), (ExitCode::from(3), ""));
    assert!(
        err.contains(&format!("no run of task {unknown} in the history")),
        "{err}"
    );
}

#[test]
fn rows_with_prompts_print_the_prompt_after_the_run_start() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(&home, &["log", "--task", TASK_A, "--prompts", "--utc"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    let lines: Vec<&str> = out.lines().collect();
    let started = lines
        .iter()
        .position(|line| line.contains("started by") && line.contains(TASK_A))
        .unwrap_or_else(|| panic!("no start line: {out}"));
    assert_eq!(lines.get(started + 1), Some(&"    PROMPT-A"), "{out}");
    assert_eq!(lines.get(started + 2), Some(&"    second line of A"), "{out}");
    assert_eq!(out.matches("PROMPT-A").count(), 1, "{out}");
    assert!(!out.contains("PROMPT-B"), "{out}");
}

#[test]
fn rows_without_prompts_are_unchanged() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(&home, &["log", "--task", TASK_A, "--utc"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert!(out.contains("started by"), "{out}");
    assert!(!out.contains("PROMPT-A"), "{out}");
}

#[test]
fn show_prompts_of_team_without_task_is_unchanged() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(&home, &["log", "--team", TEAM, "--show", "prompts", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 2, "{out}");
    assert!(out.contains("PROMPT-A") && out.contains("PROMPT-B"), "{out}");
}

/// The run `n` of the history of [`home_with_two_tasks`].
fn run_id(n: u32) -> RunId {
    format!("run-20261111-1930{n:02}-r7q2").parse().unwrap()
}

/// Adds to the history of `home` what the views of changes, reviews and usage print: the changes of both runs, one
/// review event of the team, and the usage of both runs.
fn add_changes_review_and_usage(home: &Path) {
    let team: TeamId = TEAM.parse().unwrap();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let mut records = Vec::new();
    for n in 1..=2 {
        records.push(Record::Changes(Box::new(agent_core::history::RunChanges {
            run: run_id(n),
            head_before: None,
            head_after: None,
            commits: Vec::new(),
            files: Vec::new(),
            uncommitted: Vec::new(),
        })));
    }
    records.push(Record::Event(Box::new(agent_core::history::EventRecord {
        at: at(30),
        team,
        rounds: vec![round],
        event: agent_core::history::HistoryEvent::ReviewAsked {
            pr: agent_core::state::PrNumber::new(std::num::NonZeroU32::new(7).unwrap()),
            pass: 0,
            head: "1".repeat(40).parse().unwrap(),
            reviewer: "inv-c".parse().unwrap(),
            task: TASK_B.parse().unwrap(),
            among: Vec::new(),
        },
    })));
    let mut db = HistoryDb::open(&home.join("history.db"), MaxTextBytes::default()).unwrap();
    db.write(&records).unwrap();
    let usage = |context| agent_core::cli::RunUsage {
        first_context: Some(context),
        last_context: Some(context),
        tokens_written: Some(1),
        cost_usd: None,
    };
    agent_runtime::history::Store::write_usage(
        &mut db,
        &[
            agent_runtime::history::RunUsageRecord {
                run: run_id(1),
                usage: usage(111),
            },
            agent_runtime::history::RunUsageRecord {
                run: run_id(2),
                usage: usage(222),
            },
        ],
    )
    .unwrap();
}

#[test]
fn show_runs_with_run_keeps_that_run() {
    let (_dir, home) = home_with_two_tasks();
    let second = run_id(2).to_string();

    let (code, out, err) = agent(
        &home,
        &["log", "--team", TEAM, "--run", &second, "--show", "runs", "--json"],
    );

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains(TASK_B), "{out}");
    assert!(!out.contains(TASK_A), "{out}");
}

#[test]
fn show_changes_with_task_keeps_that_tasks_changes() {
    let (_dir, home) = home_with_two_tasks();
    add_changes_review_and_usage(&home);

    let (code, out, err) = agent(&home, &["log", "--task", TASK_A, "--show", "changes", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains(&run_id(1).to_string()), "{out}");
    assert!(!out.contains(&run_id(2).to_string()), "{out}");
}

#[test]
fn show_changes_with_team_alone_keeps_every_run() {
    let (_dir, home) = home_with_two_tasks();
    add_changes_review_and_usage(&home);

    let (code, out, err) = agent(&home, &["log", "--team", TEAM, "--show", "changes", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 2, "{out}");
}

#[test]
fn show_reviews_with_team_alone_prints_the_review_events() {
    let (_dir, home) = home_with_two_tasks();
    add_changes_review_and_usage(&home);

    let (code, out, err) = agent(&home, &["log", "--team", TEAM, "--show", "reviews", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
}

#[test]
fn show_reviews_with_a_task_prints_no_review_event_because_none_belongs_to_a_run() {
    let (_dir, home) = home_with_two_tasks();
    add_changes_review_and_usage(&home);

    let (code, out, err) = agent(&home, &["log", "--task", TASK_B, "--show", "reviews", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out, "");
}

#[test]
fn show_usage_with_task_keeps_that_tasks_usage() {
    let (_dir, home) = home_with_two_tasks();
    add_changes_review_and_usage(&home);

    let (code, out, err) = agent(&home, &["log", "--task", TASK_A, "--show", "usage", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains(TASK_A) && out.contains("111"), "{out}");
    assert!(!out.contains(TASK_B), "{out}");
}

#[test]
fn show_usage_with_team_alone_keeps_every_run() {
    let (_dir, home) = home_with_two_tasks();
    add_changes_review_and_usage(&home);

    let (code, out, err) = agent(&home, &["log", "--team", TEAM, "--show", "usage", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 2, "{out}");
}

#[test]
fn show_tasks_with_a_task_still_lists_every_task_of_the_team() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(&home, &["log", "--task", TASK_A, "--show", "tasks", "--json"]);

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 2, "{out}");
    assert!(out.contains(TASK_A) && out.contains(TASK_B), "{out}");
}

#[test]
fn show_worktrees_with_an_agent_still_lists_every_task_of_the_team() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(
        &home,
        &[
            "log",
            "--team",
            TEAM,
            "--agent",
            "dev-2",
            "--show",
            "worktrees",
            "--json",
        ],
    );

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 2, "{out}");
}

#[test]
fn show_agents_of_a_round_with_an_agent_still_lists_the_participants_of_every_run() {
    let (_dir, home) = home_with_two_tasks();

    let (code, out, err) = agent(
        &home,
        &[
            "log",
            "--round",
            "round-20261111-193001-q1w2",
            "--agent",
            "dev-2",
            "--show",
            "agents",
            "--json",
        ],
    );

    assert_eq!((code, err.as_str()), (ExitCode::SUCCESS, ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("dev-1"), "{out}");
}
