//! The story of `agent log` names the decider of a question answer or a control when it is not the human, and keeps
//! a human's row as it always was.

#[cfg(test)]
mod story_decided_by {
    use std::num::NonZeroU32;

    use agent_core::decide::control::DecidedBy;
    use agent_core::history::{Cut, EventRecord, HistoryEvent, Record, SequencedRecord};
    use agent_core::ids::{RoundId, TaskId, TeamId};
    use agent_core::protocol::{Client, ControlAction, Target};
    use agent_core::state::{AnsweredVia, Timestamp};
    use agent_core::story::{PromptView, Selection, StepView, StoryOptions, render};

    const PREVIEW: StoryOptions = StoryOptions {
        prompts: PromptView::Preview,
        steps: StepView::Listed,
    };

    fn task(n: u32) -> TaskId {
        format!("task-20261111-1930{n:02}-k3x9").parse().unwrap()
    }

    fn team() -> TeamId {
        "team-20261111-193001-t5m8".parse().unwrap()
    }

    fn round() -> RoundId {
        "round-20261111-193001-q1w2".parse().unwrap()
    }

    fn story(events: Vec<HistoryEvent>) -> String {
        let at: Timestamp = "2026-11-11T19:30:10Z".parse().unwrap();
        let records: Vec<SequencedRecord> = events
            .into_iter()
            .enumerate()
            .map(|(index, event)| SequencedRecord {
                sequence: u64::try_from(index).unwrap() + 1,
                at,
                team: team(),
                rounds: vec![round()],
                record: Record::Event(Box::new(EventRecord {
                    at,
                    team: team(),
                    rounds: vec![round()],
                    event,
                })),
                cut: Cut::default(),
            })
            .collect();
        render(&records, &Selection::Round(round()), PREVIEW)
    }

    fn answered(by: Option<DecidedBy>) -> HistoryEvent {
        HistoryEvent::QuestionAnswered {
            task: task(1),
            number: NonZeroU32::MIN,
            text: "## 1. Which?\n**Verdict:** ok".to_owned(),
            via: AnsweredVia::Command,
            by,
        }
    }

    fn controlled(decided_by: Option<DecidedBy>) -> HistoryEvent {
        HistoryEvent::Controlled {
            action: ControlAction::Pause,
            target: Target::Task(task(1)),
            by: Client::Cli,
            tasks: vec![task(1)],
            decided_by,
        }
    }

    #[test]
    fn a_human_row_is_told_as_before() {
        let text = story(vec![answered(None), controlled(None)]);
        assert!(
            text.contains("task task-20261111-193001-k3x9: the human answered questions 1 (command)"),
            "{text}"
        );
        assert!(
            text.contains("the human paused task task-20261111-193001-k3x9"),
            "{text}"
        );
        assert!(!text.contains("answered by"), "{text}");
    }

    #[test]
    fn a_supervisor_row_names_the_supervisor() {
        let alpha = DecidedBy::Supervisor {
            name: "alpha".parse().unwrap(),
        };
        let text = story(vec![answered(Some(alpha.clone())), controlled(Some(alpha))]);
        assert!(text.contains("answered by supervisor alpha"), "{text}");
        assert!(text.contains("supervisor alpha paused"), "{text}");
        assert!(!text.contains("the human"), "{text}");
    }

    #[test]
    fn a_run_row_names_the_run() {
        let run = DecidedBy::Run { task: task(2) };
        let text = story(vec![answered(Some(run.clone())), controlled(Some(run))]);
        assert!(
            text.contains("answered by the run of task task-20261111-193002-k3x9"),
            "{text}"
        );
        assert!(
            text.contains("the run of task task-20261111-193002-k3x9 paused"),
            "{text}"
        );
    }
}
