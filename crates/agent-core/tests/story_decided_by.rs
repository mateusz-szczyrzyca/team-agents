//! The story of `agent log` names the decider of a question answer or a control when it is not the human, and keeps
//! a human's row as it always was.

#[cfg(test)]
#[path = "support/story_world.rs"]
mod story_world;

#[cfg(test)]
mod story_decided_by {
    use agent_core::decide::control::DecidedBy;
    use agent_core::history::HistoryEvent;
    use agent_core::protocol::{Client, ControlAction, Target};
    use agent_core::state::AnsweredVia;
    use agent_core::story::{PromptView, Selection, StepView, StoryOptions, render};

    use super::story_world::{Written, number, round, task, team};

    const PREVIEW: StoryOptions = StoryOptions {
        prompts: PromptView::Preview,
        steps: StepView::Listed,
    };

    fn story(events: Vec<HistoryEvent>) -> String {
        let mut written = Written::default();
        written.team(&team(1), 0);
        written.round(&team(1), &round(1), 1);
        for (index, event) in events.into_iter().enumerate() {
            let seconds = u32::try_from(10 + index).unwrap();
            written.event(&team(1), seconds, &[round(1)], event);
        }
        render(&written.records, &Selection::Round(round(1)), PREVIEW)
    }

    fn answered(by: Option<DecidedBy>) -> HistoryEvent {
        HistoryEvent::QuestionAnswered {
            task: task(1),
            number: number(1),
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
