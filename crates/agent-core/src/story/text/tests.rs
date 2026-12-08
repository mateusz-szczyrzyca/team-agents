//! The opinion part of the story consumed by agent log.
use super::*;
use crate::local_time::Zone;

#[test]
fn opinions_are_told_in_words_with_the_first_line_of_the_evidence() {
    let mut page = Page::default();
    let at = "2026-11-11T19:50:00Z".parse().unwrap();
    let pr = crate::state::PrNumber::new(std::num::NonZeroU32::MIN);
    let number = std::num::NonZeroU32::MIN;
    for event in [
        HistoryEvent::SecondOpinionAsked {
            pr,
            number,
            pass: 1,
            by: "claude-1".parse().unwrap(),
            why: "café path is unreachable\nCheck the boundary.".into(),
        },
        HistoryEvent::SecondOpinionEnded {
            attempt: std::num::NonZeroU32::MIN,
            pr,
            number,
            pass: 1,
            by: "inv-first".parse().unwrap(),
            why: "- inv-first (task-20261111-193001-k3x9): the run failed.\n".into(),
        },
        HistoryEvent::FindingConfirmed {
            pr,
            number,
            pass: 1,
            by: "inv-second".parse().unwrap(),
            why: "café path fails\nReproduced the defect.".into(),
        },
        HistoryEvent::FindingNotConfirmed {
            pr,
            number,
            pass: 1,
            by: "inv-third".parse().unwrap(),
            why: "café boundary is guarded\nChecked every caller.".into(),
        },
    ] {
        pull_request_event(&mut page, at, &event);
    }
    assert_eq!(page.text, include_str!("opinions.golden"));
}

#[test]
fn failed_opinion_history_distinguishes_replacement_from_exhaustion() {
    for (attempt, action) in [(1, "replaced"), (3, "exhausted")] {
        let event = serde_json::from_value::<HistoryEvent>(serde_json::json!({
            "event": "second_opinion_ended", "pr": 1, "number": 2, "pass": 1,
            "by": "inv-first", "why": "the run failed", "attempt": attempt
        }));
        assert_eq!(
            event
                .as_ref()
                .map(|event| event.kind().to_string())
                .map_err(ToString::to_string),
            Ok("second_opinion_ended".to_owned())
        );
        let event = event.unwrap();
        let mut page = Page::default();
        pull_request_event(&mut page, "2026-11-11T19:50:00Z".parse().unwrap(), &event);
        assert_eq!(
            page.text,
            format!(
                "2026-11-11T19:50:00Z  second opinion {action}: pull request #1 finding 2, pass 1, by inv-first; the run failed (second_opinion_ended)\n  ----- evidence (14 bytes) -----\nthe run failed\n  ----- end of evidence -----\n"
            )
        );
        assert_eq!(event.identities(), ["inv-first"]);
        assert_eq!(event.key(), Some("pr 1 finding 2 pass 1 by inv-first".to_owned()));
    }
}

#[test]
fn the_times_of_a_story_are_written_in_the_zone_of_its_page() {
    let mut page = Page {
        zone: Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("a literal offset is valid")),
        ..Page::default()
    };
    let at = "2026-11-11T19:50:00Z".parse().expect("a literal time is valid");
    entry(&mut page, at, "the run ended");
    assert_eq!(page.text, "2026-11-11 20:50:00  the run ended\n");
}

#[test]
fn the_reset_time_of_an_exhausted_quota_is_written_in_the_zone_of_the_story() {
    let zone = Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("a literal offset is valid"));
    let resets_at = "2026-11-21T17:00:00Z".parse().expect("a literal time is valid");
    let edge = "9999-12-31T23:30:00Z".parse().expect("a literal time is valid");

    assert_eq!(
        run_end(
            &RunEnd::QuotaExhausted {
                resets_at: Some(resets_at)
            },
            zone
        ),
        "quota exhausted (back at 2026-11-21 18:00:00)"
    );
    assert_eq!(
        run_end(&RunEnd::QuotaExhausted { resets_at: Some(edge) }, zone),
        "quota exhausted (back at 9999-12-31 23:30:00 UTC)"
    );
}

#[test]
fn the_ended_line_tells_the_exit() {
    use crate::status::RunOutcome;

    let cases = [
        (
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            Some(RunExit::Code(0)),
            "reported DONE (exit code 0)",
        ),
        (
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            Some(RunExit::Code(2)),
            "reported DONE (exit code 2)",
        ),
        (
            RunEnd::Stopped,
            Some(RunExit::Signal(15)),
            "stopped by the human (signal 15)",
        ),
        (
            RunEnd::NoStatus { exit_code: Some(1) },
            Some(RunExit::Code(1)),
            "no STATUS line (exit code 1)",
        ),
        (
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            None,
            "reported DONE",
        ),
    ];

    for (end, exit, told) in cases {
        assert_eq!(ended(&end, exit, Zone::Utc), told, "{end:?} with {exit:?}");
    }
}

#[test]
fn a_stopped_runs_story_names_the_harness_cause_or_the_human() {
    use crate::state::StopCause;
    for (cause, expected) in [
        (Some(StopCause::CommitCut), "stopped by the harness: commit_cut"),
        (None, "stopped by the human"),
    ] {
        let at = "2026-11-17T12:01:00Z".parse().unwrap();
        let run = "run-20261117-120000-a1b2".parse().unwrap();
        let team: crate::ids::TeamId = "team-20261117-120000-a1b2".parse().unwrap();
        let mut records = vec![Record::RunEnd(Box::new(RunEndRecord {
            run,
            at,
            end: RunEnd::Stopped,
            final_message: None,
        }))];
        if let Some(cause) = cause {
            let Record::RunEnd(end) = &records[0] else {
                panic!("the first record ends the run")
            };
            records.push(Record::RunStopCause {
                run: end.run.clone(),
                cause,
            });
        }
        let records = records
            .into_iter()
            .enumerate()
            .map(|(index, record)| SequencedRecord {
                sequence: u64::try_from(index).unwrap() + 1,
                at,
                team: team.clone(),
                rounds: Vec::new(),
                record,
                cut: crate::history::Cut::default(),
            })
            .collect::<Vec<_>>();
        let text = crate::story::render_in(
            &records,
            &Selection::Team(team),
            StoryOptions {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
            Zone::Utc,
        );
        assert_eq!(
            text.lines()
                .find(|line| line.trim_start().starts_with("ended:"))
                .unwrap()
                .trim(),
            format!("ended: {expected}")
        );
    }
}

#[test]
fn an_explicit_human_stop_cause_stays_human_in_the_public_story() {
    use crate::state::StopCause;
    for (cause, expected) in [
        (Some(StopCause::Human), "stopped by the human"),
        (None, "stopped by the human"),
    ] {
        let at = "2026-11-17T12:01:00Z".parse().unwrap();
        let run = "run-20261117-120000-a1b2".parse().unwrap();
        let team: crate::ids::TeamId = "team-20261117-120000-a1b2".parse().unwrap();
        let mut records = vec![Record::RunEnd(Box::new(RunEndRecord {
            run,
            at,
            end: RunEnd::Stopped,
            final_message: None,
        }))];
        if let Some(cause) = cause {
            let Record::RunEnd(end) = &records[0] else {
                panic!("the first record ends the run")
            };
            records.push(Record::RunStopCause {
                run: end.run.clone(),
                cause,
            });
        }
        let records = records
            .into_iter()
            .enumerate()
            .map(|(index, record)| SequencedRecord {
                sequence: u64::try_from(index).unwrap() + 1,
                at,
                team: team.clone(),
                rounds: Vec::new(),
                record,
                cut: crate::history::Cut::default(),
            })
            .collect::<Vec<_>>();
        let text = crate::story::render_in(
            &records,
            &Selection::Team(team),
            StoryOptions {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
            Zone::Utc,
        );
        assert_eq!(
            text.lines()
                .find(|line| line.trim_start().starts_with("ended:"))
                .unwrap()
                .trim(),
            format!("ended: {expected}")
        );
    }
}

#[test]
fn a_harness_stopped_story_keeps_process_exit_details() {
    use crate::state::StopCause;
    for (exit, expected) in [
        (
            Some(RunExit::Code(7)),
            "stopped by the harness: commit_cut (exit code 7)",
        ),
        (
            Some(RunExit::Signal(15)),
            "stopped by the harness: commit_cut (signal 15)",
        ),
        (None, "stopped by the harness: commit_cut"),
    ] {
        assert_eq!(
            super::ended_with_cause(&RunEnd::Stopped, exit, Zone::Utc, Some(StopCause::CommitCut)),
            expected
        );
    }
}
