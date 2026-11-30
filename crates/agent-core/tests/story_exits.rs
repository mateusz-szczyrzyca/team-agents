//! The exit of a run in the story: `render_with_facts` tells it in the "ended:" line, and the stories that were written
//! before the exits were kept, `render` and `render_with_usage`, do not.

#[cfg(test)]
#[path = "support/story_world.rs"]
#[expect(
    dead_code,
    reason = "the builder is shared with tests that use all of it; this file needs one team, one round and one run"
)]
mod story_world;

#[cfg(test)]
mod story_exits {
    use std::collections::BTreeMap;

    use agent_core::history::SequencedRecord;
    use agent_core::local_time::Zone;
    use agent_core::story::{PromptView, RunExit, RunFacts, Selection, StepView, StoryOptions};
    use agent_core::story::{render_with_facts, render_with_usage};

    use super::story_world::{Written, round, run, team};

    const OPTIONS: StoryOptions = StoryOptions {
        prompts: PromptView::Preview,
        steps: StepView::Listed,
    };

    /// One team with one round and one run that reported `DONE`.
    fn solo() -> Vec<SequencedRecord> {
        let mut written = Written::default();
        written.team(&team(1), 0);
        written.round(&team(1), &round(1), 1);
        written.run(&team(1), &[round(1)], 1, 2, "the prompt", 2);
        written.records
    }

    #[test]
    fn a_story_with_facts_tells_the_exit_of_a_run_in_its_ended_line() {
        let facts = RunFacts {
            usage: BTreeMap::new(),
            exits: BTreeMap::from([(run(1), RunExit::Code(2))]),
        };

        let text = render_with_facts(&solo(), &Selection::Round(round(1)), OPTIONS, Zone::Utc, &facts);

        assert!(text.contains("ended: reported DONE (exit code 2)\n"), "{text}");
    }

    #[test]
    fn a_story_with_facts_tells_no_exit_of_a_run_that_has_none() {
        let text = render_with_facts(
            &solo(),
            &Selection::Round(round(1)),
            OPTIONS,
            Zone::Utc,
            &RunFacts::default(),
        );

        assert!(text.contains("ended: reported DONE\n"), "{text}");
    }

    #[test]
    fn render_with_usage_writes_no_exit() {
        let records = solo();
        let selection = Selection::Round(round(1));
        let facts = RunFacts {
            usage: BTreeMap::new(),
            exits: BTreeMap::from([(run(1), RunExit::Code(2))]),
        };

        let text = render_with_usage(&records, &selection, OPTIONS, Zone::Utc, &facts.usage);

        assert!(!text.contains("(exit code"), "{text}");
        assert!(!text.contains("(signal"), "{text}");
        assert!(text.contains("ended: reported DONE\n"), "{text}");
    }
}
