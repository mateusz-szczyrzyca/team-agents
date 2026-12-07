//! Which step of a run shows which call: how the end a parser tells ([`CallEnd`]) is paired with the step the runtime
//! recorded for its call.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use agent_core::cli::{ActivityEvent, CallEnd};

/// The calls of one run the runtime has recorded, by their position among the steps the parser returned.
#[derive(Debug, Default)]
pub(crate) struct CallSteps {
    /// How many steps the parser has returned so far, whether they were recorded or not.
    returned: u64,
    /// The recorded calls: the position of a call among the parser's steps, its step number and its label.
    shown: BTreeMap<u64, (NonZeroU32, String)>,
}

impl CallSteps {
    /// Notes the next step the parser returned: `event`, recorded as step `number` (none when the history lost it).
    pub(crate) fn returned(&mut self, event: &ActivityEvent, number: Option<NonZeroU32>) {
        let _ = (event, number);
    }

    /// The result step of `end`, when the step of its call is known.
    pub(crate) fn ended(&mut self, end: &CallEnd) -> Option<ActivityEvent> {
        let _ = end;
        None
    }
}
