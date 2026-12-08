use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
use agent_runtime::run::{FinishedRun, Progress};

use super::{pool_run_end, pool_run_end_time};
use crate::daemon::owner::{Outcome, RunEnd, RunVerdict};
use crate::fixtures::at;

/// A finished run that ended with `end` and said `final_message`.
fn finished(end: RunEnd, final_message: Option<&str>) -> Outcome {
    Outcome::Verdict(Box::new(RunVerdict::Finished(Box::new(FinishedRun {
        classified: Classified { end, pause: None },
        finish: RunFinish {
            exit: ExitStatus::Code(0),
            stopped_by: StoppedBy::Nobody,
        },
        session: None,
        final_message: final_message.map(str::to_owned),
        progress: Progress::Made,
        used_tool: true,
    }))))
}

/// A clock set back during the run must not end the run before its request started.
#[test]
fn a_pool_run_never_ends_before_its_request_started() {
    assert_eq!(pool_run_end_time(at(5), Some(at(9))), at(9));
}

/// A clock that went on gives its own time, and a request with no known start leaves the clock alone.
#[test]
fn a_pool_run_ends_when_the_clock_says_after_its_start() {
    assert_eq!(pool_run_end_time(at(9), Some(at(5))), at(9));
    assert_eq!(pool_run_end_time(at(3), None), at(3));
}

/// A job whose engine failed ended with no status and no exit code, and carries no final message: the engine's error
/// is not what the agent said.
#[test]
fn a_failed_pool_run_ends_with_no_status_and_no_final_message() {
    let outcome = Outcome::Failed("the engine could not start the CLI".to_owned());

    let (end, message) = pool_run_end(&outcome);

    assert_eq!(end, RunEnd::NoStatus { exit_code: None });
    assert_eq!(message, None);
}

/// A run that went to its end records its classified end and what the agent said last.
#[test]
fn a_finished_pool_run_keeps_its_end_and_final_message() {
    let outcome = finished(RunEnd::NoStatus { exit_code: Some(3) }, Some("all done"));

    let (end, message) = pool_run_end(&outcome);

    assert_eq!(end, RunEnd::NoStatus { exit_code: Some(3) });
    assert_eq!(message, Some("all done"));
}

/// A run cut by a shutdown of the daemon ended with no status and no exit code.
#[test]
fn an_interrupted_pool_run_ends_with_no_status() {
    let outcome = Outcome::Verdict(Box::new(RunVerdict::Interrupted { session: None }));

    let (end, message) = pool_run_end(&outcome);

    assert_eq!(end, RunEnd::NoStatus { exit_code: None });
    assert_eq!(message, None);
}

#[tokio::test]
async fn end_run_records_harness_causes_beside_the_end_and_omits_human_stops() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{solo_state, task, team_id};
    use agent_core::history::{MaxTextBytes, Record};
    use agent_core::state::StopCause;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, Store, TracingReporter};
    use std::sync::Arc;
    for (cause, end, expected) in [
        (None, RunEnd::Stopped, None),
        (Some(StopCause::Human), RunEnd::Stopped, None),
        (Some(StopCause::CommitCut), RunEnd::Stopped, Some(StopCause::CommitCut)),
        (
            Some(StopCause::RoundOverdue),
            RunEnd::Stopped,
            Some(StopCause::RoundOverdue),
        ),
        (Some(StopCause::LeadShift), RunEnd::Stopped, Some(StopCause::LeadShift)),
        (Some(StopCause::Swap), RunEnd::Stopped, Some(StopCause::Swap)),
        (
            Some(StopCause::OutsideRound),
            RunEnd::Stopped,
            Some(StopCause::OutsideRound),
        ),
        (
            Some(StopCause::SilentOpinion),
            RunEnd::Stopped,
            Some(StopCause::SilentOpinion),
        ),
        (
            Some(StopCause::Investigation),
            RunEnd::Stopped,
            Some(StopCause::Investigation),
        ),
        (Some(StopCause::CommitCut), RunEnd::Hung, None),
    ] {
        let daemon = Daemon::new(&solo_state(), None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let start = stopped_run_start(&daemon);
        owner
            .member_mut(&task(1))
            .unwrap()
            .1
            .begin_run(start.run.clone(), at(0), None)
            .unwrap();
        let path = daemon.home.history_file();
        let mut db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
        db.write(&[Record::Run(Box::new(start.clone()))]).unwrap();
        let started = History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: DEFAULT_QUEUE,
            },
        )
        .unwrap();
        owner = owner.with_history(started.history.clone());
        if let Some(cause) = cause {
            owner.stop_causes.insert(task(1), cause);
        }
        owner
            .end_run(&task(1), &team_id(0), at(1), end.clone(), false, None, &mut Vec::new())
            .unwrap();
        started.writer.close().unwrap();
        let reader = Reader::open(&path).unwrap();
        assert_eq!(reader.run(&start.run).unwrap().unwrap().stop_cause, expected);
        let records = reader.team_records(&team_id(0)).unwrap();
        let mut expected_records = vec![
            Record::Run(Box::new(start.clone())),
            Record::RunEnd(Box::new(agent_core::history::RunEndRecord {
                run: start.run.clone(),
                at: at(1),
                end,
                final_message: None,
            })),
        ];
        if let Some(cause) = expected {
            expected_records.push(Record::RunStopCause { run: start.run, cause });
        }
        assert_eq!(
            records.into_iter().map(|record| record.record).collect::<Vec<_>>(),
            expected_records
        );
        assert_eq!(owner.stop_causes.get(&task(1)), None);
    }
}

/// A real run-start fixture for the stop-cause persistence cases.
fn stopped_run_start(daemon: &crate::daemon::owner::fixture::Daemon) -> agent_core::history::RunStart {
    use crate::fixtures::{task, team_id};
    use agent_core::history::{AgentIdentity, RunStart, RunWhy};
    use agent_core::kinds::{CliKind, Role, Tier};
    let run = "run-20261117-120000-a1b2".parse().unwrap();
    RunStart {
        run,
        team: team_id(0),
        task: task(1),
        at: at(0),
        agent: AgentIdentity {
            name: "codex-1".into(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Solo,
        rounds: Vec::new(),
        why: RunWhy::FirstRun,
        prompt: "Work".into(),
        worktree: daemon.home.absolute_root().clone(),
        branch: "main".parse().unwrap(),
        session: None,
    }
}

#[tokio::test]
async fn human_stops_preserve_history_without_losing_records() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{solo_state, task, team_id};
    use agent_core::history::{MaxTextBytes, Record};
    use agent_core::state::StopCause;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, Store, TracingReporter};
    use std::sync::Arc;
    for (cause, end, expected) in [
        (None, RunEnd::Stopped, None),
        (Some(StopCause::Human), RunEnd::Stopped, None),
    ] {
        let daemon = Daemon::new(&solo_state(), None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let start = stopped_run_start(&daemon);
        owner
            .member_mut(&task(1))
            .unwrap()
            .1
            .begin_run(start.run.clone(), at(0), None)
            .unwrap();
        let path = daemon.home.history_file();
        let mut db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
        db.write(&[Record::Run(Box::new(start.clone()))]).unwrap();
        let started = History::start(
            db,
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: DEFAULT_QUEUE,
            },
        )
        .unwrap();
        owner = owner.with_history(started.history.clone());
        if let Some(cause) = cause {
            owner.stop_causes.insert(task(1), cause);
        }
        owner
            .end_run(&task(1), &team_id(0), at(1), end.clone(), false, None, &mut Vec::new())
            .unwrap();
        started.writer.close().unwrap();
        assert_eq!(started.history.health().lost, 0, "{cause:?}");
        let reader = Reader::open(&path).unwrap();
        assert_eq!(reader.run(&start.run).unwrap().unwrap().stop_cause, expected);
        let records = reader.team_records(&team_id(0)).unwrap();
        let mut expected_records = vec![
            Record::Run(Box::new(start.clone())),
            Record::RunEnd(Box::new(agent_core::history::RunEndRecord {
                run: start.run.clone(),
                at: at(1),
                end,
                final_message: None,
            })),
        ];
        if let Some(cause) = expected {
            expected_records.push(Record::RunStopCause { run: start.run, cause });
        }
        assert_eq!(
            records.into_iter().map(|record| record.record).collect::<Vec<_>>(),
            expected_records
        );
        assert_eq!(owner.stop_causes.get(&task(1)), None);
    }
}
