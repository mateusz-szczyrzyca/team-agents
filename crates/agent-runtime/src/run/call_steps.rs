//! Which step of a run shows which call: how the end a parser tells ([`CallEnd`]) is paired with the step the runtime
//! recorded for its call.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use agent_core::cli::{ActivityEvent, CallEnd, CallResult, EmittedCall};

/// The most calls kept at once; a stream that never ends its calls has its oldest forgotten, so that its memory is
/// bounded. A result that comes for a forgotten call is not told.
const MAX_CALLS: usize = 1024;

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
        let position = self.returned;
        self.returned = self.returned.saturating_add(1);
        let (Some(number), Some(label)) = (number, call_label(event)) else {
            return;
        };
        self.shown.insert(position, (number, label));
        if self.shown.len() > MAX_CALLS {
            self.shown.pop_first();
        }
    }

    /// The number of the step recorded for the call at position `call` of the parser's steps, when it is still open here.
    pub(crate) fn number_of(&self, call: EmittedCall) -> Option<NonZeroU32> {
        self.shown.get(&call.0).map(|(number, _)| *number)
    }

    /// The result step of a call the stream never showed: `call` is recorded as step `number`, and `result` is its end.
    pub(crate) fn ended_unseen(call: &ActivityEvent, number: NonZeroU32, result: CallResult) -> Option<ActivityEvent> {
        Some(ActivityEvent::Ended {
            call: number,
            label: call_label(call)?,
            result,
        })
    }

    /// The result step of `end`, when the step of its call is known. A call ends once.
    pub(crate) fn ended(&mut self, end: &CallEnd) -> Option<ActivityEvent> {
        let (call, label) = self.shown.remove(&end.call.0)?;
        Some(ActivityEvent::Ended {
            call,
            label,
            result: end.result.clone(),
        })
    }
}

/// What a result says of its call: the kind and the whole step on one line, or none for a step that is not a call. The
/// label is kept whole so that the history can mask a value anywhere in it and the log cuts it only when it shows it.
fn call_label(event: &ActivityEvent) -> Option<String> {
    let (kind, text) = match event {
        ActivityEvent::Command(text) => ("command: ", text.clone()),
        ActivityEvent::FileEdit { path } => ("file edit: ", path.clone()),
        ActivityEvent::BusCall { tool, arguments } => ("bus call: ", format!("{tool} {arguments}")),
        ActivityEvent::ToolCall { name, summary } => ("tool call: ", format!("{name} {summary}")),
        ActivityEvent::Text(_)
        | ActivityEvent::Ended { .. }
        | ActivityEvent::Error(_)
        | ActivityEvent::Info(_)
        | ActivityEvent::Control { .. } => return None,
    };
    Some(format!("{kind}{text}"))
}
