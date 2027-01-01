//! Bounded story rendering: the byte budget and cancellation stop the render early.

use std::cell::Cell;

use agent_core::history::{Cut, Record, SequencedRecord, TeamStart};
use agent_core::ids::{InvalidId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::MergeMode;
use agent_core::story::{
    PromptView, RunFacts, Selection, StepView, StoryOptions, StoryStop, json_lines, render_with_facts, try_json_lines,
    try_render_with_facts,
};

fn team() -> Result<TeamId, InvalidId> {
    "team-20261121-132909-4qem".parse()
}

fn record() -> Result<SequencedRecord, Box<dyn std::error::Error>> {
    let at = "2026-11-21T12:50:00Z".parse()?;
    Ok(SequencedRecord {
        sequence: 1,
        at,
        team: team()?,
        rounds: Vec::new(),
        record: Record::Team(Box::new(TeamStart {
            team: team()?,
            at,
            repo: "example".to_owned(),
            base_branch: "main".parse()?,
            merge: MergeMode::NoMerge,
            task_list: "1.1 Do the thing\n".to_owned(),
            plan: Vec::new(),
        })),
        cut: Cut::default(),
    })
}

const OPTIONS: StoryOptions = StoryOptions {
    prompts: PromptView::Preview,
    steps: StepView::Listed,
};

#[test]
fn a_story_over_the_budget_is_refused_before_it_is_built() -> Result<(), Box<dyn std::error::Error>> {
    let records = vec![record()?];
    let selection = Selection::Team(team()?);
    let facts = RunFacts::default();
    let whole = render_with_facts(&records, &selection, OPTIONS, Zone::Utc, &facts);

    assert_eq!(
        try_render_with_facts(&records, &selection, OPTIONS, Zone::Utc, &facts, whole.len(), || false,)
            .expect("the exact budget fits"),
        whole
    );
    assert_eq!(
        try_render_with_facts(
            &records,
            &selection,
            OPTIONS,
            Zone::Utc,
            &facts,
            whole.len() - 1,
            || false,
        )
        .expect_err("one byte less does not fit"),
        StoryStop::TooLarge
    );
    Ok(())
}

#[test]
fn a_cancelled_story_render_stops() -> Result<(), Box<dyn std::error::Error>> {
    let records = vec![record()?];
    let selection = Selection::Team(team()?);
    let facts = RunFacts::default();

    let error = try_render_with_facts(&records, &selection, OPTIONS, Zone::Utc, &facts, usize::MAX, || true)
        .expect_err("the render is cancelled");

    assert_eq!(error, StoryStop::Cancelled);
    Ok(())
}

#[test]
fn json_lines_respect_the_budget_and_cancellation() -> Result<(), Box<dyn std::error::Error>> {
    let records = vec![record()?];
    let selection = Selection::Team(team()?);
    let whole = json_lines(&records, &selection)
        .into_iter()
        .fold(String::new(), |mut text, line| {
            text.push_str(&line);
            text.push('\n');
            text
        });

    assert_eq!(
        try_json_lines(&records, &selection, whole.len(), || false).expect("the exact budget fits"),
        whole
    );
    assert_eq!(
        try_json_lines(&records, &selection, whole.len() - 1, || false).expect_err("one byte less"),
        StoryStop::TooLarge
    );
    assert_eq!(
        try_json_lines(&records, &selection, usize::MAX, || true).expect_err("cancelled"),
        StoryStop::Cancelled
    );
    Ok(())
}

#[test]
fn a_json_line_stops_when_cancelled_during_its_serialization() -> Result<(), Box<dyn std::error::Error>> {
    let mut stored = record()?;
    if let Record::Team(team) = &mut stored.record {
        team.task_list = "\u{1}".repeat(4_096);
    }
    let records = vec![stored];
    let selection = Selection::Team(team()?);
    let calls = Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 1
    };

    let error = try_json_lines(&records, &selection, usize::MAX, cancelled)
        .expect_err("cancellation during serialization stops the line");

    assert_eq!(error, StoryStop::Cancelled);
    Ok(())
}

#[test]
fn an_escaped_json_record_over_the_budget_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let mut stored = record()?;
    if let Record::Team(team) = &mut stored.record {
        team.task_list = "\u{1}".repeat(1_024);
    }
    let records = vec![stored];
    let selection = Selection::Team(team()?);
    let whole = json_lines(&records, &selection).join("\n") + "\n";
    assert!(whole.len() > 1_024 * 5, "the escaped line is far larger than the text");

    assert_eq!(
        try_json_lines(&records, &selection, whole.len() - 1, || false).expect_err("one byte less"),
        StoryStop::TooLarge
    );
    assert_eq!(
        try_json_lines(&records, &selection, whole.len(), || false).expect("the exact budget fits"),
        whole
    );
    Ok(())
}
