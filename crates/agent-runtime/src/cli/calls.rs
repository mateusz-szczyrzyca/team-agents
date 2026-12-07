//! The calls a parser has shown and not yet seen end: the pairing of a result with its call.
//!
//! A parser counts the steps it returns; the position of a call among them is how the runtime finds the step it
//! recorded for the call ([`EmittedCall`]). The CLIs name a call by an ID of their own, which is how a result is paired
//! with its call when several are open at once.

#[cfg(test)]
mod tests;

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::hash::Hasher;

use agent_core::cli::{ActivityEvent, CallEnd, CallOutcome, CallResult, EmittedCall, UnseenEnd};

/// The most calls that are open at once. A stream that opens more has its oldest calls forgotten, so that one that never
/// closes its calls cannot grow the parser's memory without bound; a result that comes for a forgotten call is not told.
const MAX_OPEN_CALLS: usize = 256;

/// The most IDs of calls that ended that are remembered, so that a completion the stream repeats is told apart from the
/// end of a call it never showed. Past it the oldest are forgotten: a repeat that late is told as an end of its own.
const MAX_CLOSED_CALLS: usize = 1024;

/// What became of the call an end names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// The call was open: its end is told for it.
    Paired,
    /// The call had already ended: the end is a repeat and nothing is told.
    Repeated,
    /// The stream never showed the call, or it was forgotten: the caller tells the call with its end.
    NeverOpened,
}

/// The end of a call the stream never showed, as it was told: what identifies a completion the stream repeats. The call
/// and its result are kept as fingerprints, so that the memory of a run of very long commands stays small.
#[derive(Debug)]
struct ToldUnseen {
    /// The ID the CLI gave the call.
    id: String,
    /// The [`fingerprint`] of the call, taken from all that the stream recorded of it.
    call: u64,
    /// The [`fingerprint`] of how it ended.
    result: u64,
}

/// A number that two equal values share and two different values almost never do: the hash of the text `Debug` makes of
/// `value`. The same process always gives the same number, which is all the memory of told ends needs.
fn fingerprint(value: &(impl fmt::Debug + ?Sized)) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(format!("{value:?}").as_bytes());
    hasher.finish()
}

/// The calls of one run, by the ID the CLI gives them.
#[derive(Debug, Default)]
pub(crate) struct Calls {
    /// How many steps the parser has returned from the lines before the one it reads now.
    returned: u64,
    /// The calls shown that have not ended, by the CLI's ID, with their positions.
    open: BTreeMap<String, EmittedCall>,
    /// The IDs of the calls that ended, oldest first, at most [`MAX_CLOSED_CALLS`].
    closed_order: VecDeque<String>,
    /// The same IDs as `closed_order`, for the lookup.
    closed: BTreeSet<String>,
    /// The ends told for calls the stream never showed, oldest first, at most [`MAX_CLOSED_CALLS`]. A stream may number
    /// unrelated calls alike, so a repeat is the same ID, the same call and the same result, whatever was told between.
    told_unseen: VecDeque<ToldUnseen>,
    /// The ends found in the line read last.
    ends: Vec<CallEnd>,
    /// The ends of calls the stream never showed, found in the line read last.
    unseen: Vec<UnseenEnd>,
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

    /// Notes that the call named `id` ended with `result`. A call that was never opened has no step to end: the caller
    /// shows its call with the end (see [`Closed::NeverOpened`] and [`Calls::tell_unseen_once`]).
    pub(crate) fn close(&mut self, id: Option<&str>, result: CallResult) -> Closed {
        let Some(id) = id else {
            return Closed::NeverOpened;
        };
        match self.open.remove(id) {
            Some(call) => {
                self.ends.push(CallEnd { call, result });
                self.remember_closed(id);
                Closed::Paired
            }
            None if self.closed.contains(id) => Closed::Repeated,
            None => Closed::NeverOpened,
        }
    }

    /// Whether the call named `id` ended before.
    pub(crate) fn was_closed(&self, id: &str) -> bool {
        self.closed.contains(id)
    }

    /// Notes that the call named `id` ended, so that a repeat of its end is known for one. The oldest ID is forgotten
    /// past [`MAX_CLOSED_CALLS`].
    pub(crate) fn remember_closed(&mut self, id: &str) {
        if !self.closed.insert(id.to_owned()) {
            return;
        }
        self.closed_order.push_back(id.to_owned());
        while self.closed_order.len() > MAX_CLOSED_CALLS
            && let Some(oldest) = self.closed_order.pop_front()
        {
            self.closed.remove(&oldest);
        }
    }

    /// Whether the end of the call named `id`, whose start the stream never showed, was told before: the same ID, the
    /// same call and the same result. `call` is everything the stream recorded of the call, not only what its step
    /// shows: two calls that differ in an argument the step leaves out are two calls. A call that was not told before
    /// is remembered, up to [`MAX_CLOSED_CALLS`].
    pub(crate) fn tell_unseen_once(
        &mut self,
        id: Option<&str>,
        call: &(impl fmt::Debug + ?Sized),
        result: &CallResult,
    ) -> Closed {
        let Some(id) = id else {
            return Closed::NeverOpened;
        };
        let (call, result) = (fingerprint(call), fingerprint(result));
        if self
            .told_unseen
            .iter()
            .any(|told| told.id == id && told.call == call && told.result == result)
        {
            return Closed::Repeated;
        }
        self.told_unseen.push_back(ToldUnseen {
            id: id.to_owned(),
            call,
            result,
        });
        while self.told_unseen.len() > MAX_CLOSED_CALLS {
            self.told_unseen.pop_front();
        }
        Closed::NeverOpened
    }

    /// Whether the call named `id` was shown and has not ended.
    pub(crate) fn is_open(&self, id: &str) -> bool {
        self.open.contains_key(id)
    }

    /// The calls shown that have not ended, oldest first.
    pub(crate) fn unfinished(&self) -> Vec<EmittedCall> {
        let mut calls: Vec<EmittedCall> = self.open.values().copied().collect();
        calls.sort();
        calls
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

    /// Notes that `call`, whose start the stream never showed, ended with `result`.
    pub(crate) fn end_unseen(&mut self, call: ActivityEvent, result: CallResult) {
        self.unseen.push(UnseenEnd { call, result });
    }

    /// The ends of calls never shown, of the line read last, once.
    pub(crate) fn take_unseen(&mut self) -> Vec<UnseenEnd> {
        std::mem::take(&mut self.unseen)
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
