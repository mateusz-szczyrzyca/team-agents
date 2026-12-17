//! The span of a run row, as the worker time of a round reads it.

use super::*;
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, RunEndRecord, RunStart, RunWhy};
use agent_core::ids::{BranchName, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Tier};
use agent_core::state::RunEnd;
use std::str::FromStr;

/// A run row of `role` that started at `start` and ended at `end` (or is still going).
fn row(role: Role, start: &str, end: Option<&str>) -> RunRow {
    let run = RunId::from_str("run-20261217-120000-aaaa").unwrap();
    RunRow {
        start: Stored {
            value: RunStart {
                run: run.clone(),
                team: TeamId::from_str("team-20261217-120000-aaaa").unwrap(),
                task: TaskId::from_str("task-20261217-120000-aaaa").unwrap(),
                at: start.parse().unwrap(),
                agent: AgentIdentity {
                    name: "member-one".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Claude,
                    model: None,
                },
                role,
                rounds: Vec::new(),
                why: RunWhy::FirstRun,
                prompt: String::new(),
                worktree: AbsolutePath::from_str("/home/you/agents/worktrees/example/one").unwrap(),
                branch: BranchName::from_str("agents/member-one/task-1").unwrap(),
                session: None,
            },
            cut: Cut::default(),
        },
        launch: None,
        end: end.map(|at| Stored {
            value: RunEndRecord {
                run,
                at: at.parse().unwrap(),
                end: RunEnd::Stopped,
                final_message: None,
            },
            cut: Cut::default(),
        }),
        stop_cause: None,
    }
}

#[test]
fn run_row_span_has_role_start_and_end() {
    let span = row(Role::Worker, "2026-12-17T10:05:00Z", Some("2026-12-17T10:13:00Z")).span();
    assert_eq!(
        span,
        RunSpan {
            role: Role::Worker,
            start: "2026-12-17T10:05:00Z".parse().unwrap(),
            end: Some("2026-12-17T10:13:00Z".parse().unwrap()),
        }
    );
}

#[test]
fn run_row_span_of_a_running_run_has_no_end() {
    let span = row(Role::Member, "2026-12-17T10:05:00Z", None).span();
    assert_eq!(span.role, Role::Member);
    assert_eq!(span.end, None);
}
