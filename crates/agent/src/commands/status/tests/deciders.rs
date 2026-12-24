//! `agent status` names who answered a question or allowed a change in the checks when it was not the human.

use std::num::NonZeroU32;

use agent_core::decide::checks::Subject;
use agent_core::decide::control::DecidedBy;
use agent_core::protocol::{RoundDetail, TeamSummary};
use agent_core::state::{AnsweredVia, Basis, ChecksRecord, CommitId, Covers, Question, State};

use super::{render, render_round};
use crate::fixtures::{at, task, team_id, team_state};

fn supervisor_alpha() -> DecidedBy {
    DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    }
}

/// The sample team with question 1 of the member's task answered by `by` (`None` is the human).
fn team_with_answer(by: Option<DecidedBy>) -> State {
    let mut state = team_state();
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        let file = "/home/dev/agents-test/tasks/test/questions-1.md".parse().unwrap();
        member
            .ask_question(Question::new(NonZeroU32::new(1).unwrap(), file, at(5)))
            .unwrap();
        member
            .answer_question(NonZeroU32::new(1).unwrap(), at(32), AnsweredVia::SavedFile, by)
            .unwrap();
    }
    state
}

#[test]
fn a_supervisors_answer_is_named_in_the_task_status() {
    let state = team_with_answer(Some(supervisor_alpha()));

    let text = render(&[TeamSummary::from(&state.teams()[0])]);

    assert!(text.contains("answered by supervisor alpha at 19:15"), "{text}");
}

#[test]
fn a_humans_answer_adds_nothing_to_the_task_status() {
    let human = team_with_answer(None);

    let text = render(&[TeamSummary::from(&human.teams()[0])]);
    let plain = render(&[TeamSummary::from(&team_state().teams()[0])]);

    assert_eq!(text, plain);
    assert!(!text.contains("answered by"), "{text}");
}

/// The sample team with round 1 of item 1.2 open.
fn team_with_round() -> State {
    let mut state = team_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(
            "round-20261111-153001-q1w2".parse().unwrap(),
            Some("1.2".parse().unwrap()),
            at(10),
        )
        .unwrap();
    state
}

/// A checks record in which `by` allowed `tests/old.txt` for item 1.2.
fn record_allowed_by(by: DecidedBy) -> ChecksRecord {
    let mut record = ChecksRecord::default();
    let item = "1.2".parse().unwrap();
    let subject = Subject::Path("tests/old.txt".parse().unwrap());
    let basis = Basis {
        head: "1111111111111111111111111111111111111111".parse::<CommitId>().unwrap(),
        covers: Covers::Everything,
    };
    record.allow_on(&[item], &[subject], &basis, by);
    record
}

fn round_detail_with(state: &State, record: &ChecksRecord) -> RoundDetail {
    let team = &state.teams()[0];
    let round = team.round(&"round-20261111-153001-q1w2".parse().unwrap()).unwrap();
    RoundDetail::new(team, round, Vec::new()).with_allowed_by(record)
}

#[test]
fn a_supervisors_allowance_is_named_in_the_round_status() {
    let state = team_with_round();
    let record = record_allowed_by(supervisor_alpha());

    let text = render_round(&round_detail_with(&state, &record));

    assert!(text.contains("allowed by supervisor alpha: `tests/old.txt`"), "{text}");
}

#[test]
fn a_humans_allowance_adds_nothing_to_the_round_status() {
    let state = team_with_round();
    let human = record_allowed_by(DecidedBy::Human);

    let text = render_round(&round_detail_with(&state, &human));
    let plain = render_round(&round_detail_with(&state, &ChecksRecord::default()));

    assert_eq!(text, plain);
    assert!(!text.contains("allowed by"), "{text}");
}
