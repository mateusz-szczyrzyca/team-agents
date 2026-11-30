//! The story of a round as `agent log --round` prints it, read from the history without writing it.

use std::collections::BTreeSet;
use std::path::Path;

use agent_core::history::{Record, SequencedRecord};
use agent_core::ids::{RoundId, RunId};
use agent_core::local_time::Zone;
use agent_core::story::{PromptView, RunExit, RunFacts, Selection, StepView, StoryOptions, render_with_facts};
use agent_runtime::history::{ReadError, Reader};

/// The story options of the page: what `agent log --round` prints without flags.
const OPTIONS: StoryOptions = StoryOptions {
    prompts: PromptView::Preview,
    steps: StepView::Listed,
};

/// Why the story of a round cannot be shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoryError {
    /// The history cannot be read.
    #[error("cannot read the history of the round")]
    Read(#[from] ReadError),
    /// The task that reads the history ended without a result.
    #[error("cannot read the history of the round")]
    Task(#[source] tokio::task::JoinError),
}

/// The story of `round` in the history at `history`, with its times in `zone`; empty when there is no history yet or
/// the round has no record.
///
/// # Errors
/// [`StoryError::Read`] when the history file exists but cannot be read.
pub(crate) fn story_of(history: &Path, round: &RoundId, zone: Zone) -> Result<String, StoryError> {
    // The history is only read, so a file that is not there is the specified start of a home, not a race to handle.
    if !history.is_file() {
        return Ok(String::new());
    }
    let reader = match Reader::open(history) {
        Ok(reader) => reader,
        // A history no daemon has written to yet has no record of the round.
        Err(ReadError::Empty { .. }) => return Ok(String::new()),
        Err(source) => return Err(StoryError::Read(source)),
    };
    let records = reader.round_records(round)?;
    let facts = facts_of(&reader, &records)?;
    Ok(render_with_facts(
        &records,
        &Selection::Round(round.clone()),
        OPTIONS,
        zone,
        &facts,
    ))
}

/// The exit and the usage of each run of `records` that ended; a history without them has none of either.
fn facts_of(reader: &Reader, records: &[SequencedRecord]) -> Result<RunFacts, ReadError> {
    let runs: Vec<RunId> = records
        .iter()
        .filter_map(|stored| match &stored.record {
            Record::RunEnd(end) => Some(end.run.clone()),
            _ => None,
        })
        .collect::<BTreeSet<RunId>>()
        .into_iter()
        .collect();
    let exits = reader
        .run_exits(&runs)?
        .into_iter()
        .map(|(run, exit)| (run, RunExit::from(exit)))
        .collect();
    Ok(RunFacts {
        usage: reader.run_usages(&runs)?,
        exits,
    })
}
