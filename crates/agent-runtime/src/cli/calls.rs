//! The calls a parser has shown and not yet seen end: the pairing of a result with its call.
//!
//! A parser counts the steps it returns; the position of a call among them is how the runtime finds the step it
//! recorded for the call ([`EmittedCall`]). The CLIs name a call by an ID of their own, which is how a result is paired
//! with its call when several are open at once.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use agent_core::cli::{CallEnd, CallOutcome, CallResult, EmittedCall};

/// The most calls that are open at once. A stream that opens more has its oldest calls forgotten, so that one that never
/// closes its calls cannot grow the parser's memory without bound; a result that comes for a forgotten call is not told.
const MAX_OPEN_CALLS: usize = 256;

/// The calls of one run, by the ID the CLI gives them.
#[derive(Debug, Default)]
pub(crate) struct Calls {
    /// How many steps the parser has returned from the lines before the one it reads now.
    returned: u64,
    /// The calls shown that have not ended, by the CLI's ID, with their positions.
    open: BTreeMap<String, EmittedCall>,
    /// The ends found in the line read last.
    ends: Vec<CallEnd>,
}

impl Calls {
    /// The position of the step that will stand `position` steps into the line being read.
    fn at(&self, position: usize) -> EmittedCall {
        // A position past `u64` cannot happen on a platform with 64-bit or smaller addresses; the largest value is the
        // honest bound, and it never matches a step that was recorded.
        EmittedCall(
            self.returned
                .saturating_add(u64::try_from(position).unwrap_or(u64::MAX)),
        )
    }

    /// Notes that the call named `id` is the step at `position` of the line being read. A call without an ID cannot be
    /// paired later, so it is not kept.
    pub(crate) fn open(&mut self, id: Option<&str>, position: usize) {
        let Some(id) = id else {
            return;
        };
        if self.open.len() >= MAX_OPEN_CALLS
            && !self.open.contains_key(id)
            && let Some(oldest) = self
                .open
                .iter()
                .min_by_key(|(_, call)| **call)
                .map(|(oldest, _)| oldest.clone())
        {
            self.open.remove(&oldest);
        }
        self.open.insert(id.to_owned(), self.at(position));
    }

    /// Notes that the call named `id` ended with `result`; a call that was never opened has no end to tell.
    pub(crate) fn close(&mut self, id: Option<&str>, result: CallResult) {
        if let Some(call) = id.and_then(|id| self.open.remove(id)) {
            self.ends.push(CallEnd { call, result });
        }
    }

    /// Notes that the step at `position` of the line being read ended in the same line.
    pub(crate) fn end_here(&mut self, position: usize, result: CallResult) {
        self.ends.push(CallEnd {
            call: self.at(position),
            result,
        });
    }

    /// Notes that the line read last returned `steps` steps.
    pub(crate) fn line_read(&mut self, steps: usize) {
        self.returned = self.returned.saturating_add(u64::try_from(steps).unwrap_or(u64::MAX));
    }

    /// The ends of the line read last, once.
    pub(crate) fn take(&mut self) -> Vec<CallEnd> {
        std::mem::take(&mut self.ends)
    }
}

/// How a call went when the CLI only says whether it failed, with the first line of the error when it did.
pub(crate) fn result_of(failure: Option<&str>) -> CallResult {
    CallResult {
        outcome: failure.map_or(CallOutcome::Ok, |_| CallOutcome::Failed),
        exit_code: None,
        duration: None,
        failure: failure.and_then(first_line),
    }
}

/// The first line of `text` that has something in it, trimmed.
pub(crate) fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}
