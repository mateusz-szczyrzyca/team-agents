//! Which `SPLIT: <item>` line of a coordinator's final message the harness takes, and which it refuses.
//!
//! A line that names an item of the team that is not split yet is a proposal (read and judged by [`approval`]). A line the
//! harness cannot take — the item is split already, or no item of the team has that name — is a refusal that its author is
//! told, so that it is never left waiting for a correction nobody asked it for.
//!
//! [`approval`]: super::approval

use std::collections::BTreeSet;

use crate::ids::ItemId;

/// What a line of the final message starts with when it submits a split; the item follows.
const SPLIT_PREFIX: &str = "SPLIT:";

/// What the `SPLIT:` lines of a message ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    /// The message has no `SPLIT:` line.
    NotSubmitted,
    /// The message proposes a split of this item.
    Taken(ItemId),
    /// The harness cannot take the submission.
    Refused(Refusal),
}

/// Why a `SPLIT:` line cannot be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The item has a plan already: an item is split once, and what does not fit its parts is a task of its own.
    AlreadySplit {
        /// The item.
        item: ItemId,
    },
    /// The item has no open working round, so no round could deliver the first part: it is pending, or between rounds.
    NotWorking {
        /// The item.
        item: ItemId,
    },
    /// The item has an open pull request (`InReview`, `Fixing` or `Approved`): a split takes over the round before its
    /// pull request, so it is not taken now.
    InPullRequest {
        /// The item.
        item: ItemId,
    },
    /// No item of the team has the name that follows `SPLIT:`.
    UnknownItem {
        /// What follows `SPLIT:`, trimmed.
        text: String,
    },
}

/// What the `SPLIT:` lines of `message` ask of a team with `items`, of which those in `split` are split already.
///
/// Only a line that has the form of a proposal counts: `SPLIT:` and an item number, or a part of one (`1.1a`). One that names
/// an item that is not split wins, in the order of `items`; otherwise the first line that names a split item, or a part of
/// one, is refused as such (a part is not split again, #757), and otherwise the first line is refused as naming no item of
/// the team.
#[must_use]
pub fn judge_submission(items: &[ItemId], split: &BTreeSet<ItemId>, message: Option<&str>) -> Submission {
    let named: Vec<&str> = message
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().strip_prefix(SPLIT_PREFIX))
        .map(str::trim)
        // Only `SPLIT:` and an item number or a part is a submission: `SPLIT: none` in a report asks nothing.
        .filter(|text| item_of(text).is_some() || part_of(text).is_some())
        .collect();
    let Some(first) = named.first() else {
        return Submission::NotSubmitted;
    };
    let is_named = |item: &ItemId| named.iter().any(|text| *text == item.to_string());
    if let Some(item) = items.iter().find(|item| !split.contains(item) && is_named(item)) {
        return Submission::Taken(*item);
    }
    if let Some(item) = named.iter().find_map(|text| {
        let item = item_of(text).or_else(|| part_of(text))?;
        items.iter().find(|known| split.contains(known) && **known == item)
    }) {
        return Submission::Refused(Refusal::AlreadySplit { item: *item });
    }
    Submission::Refused(Refusal::UnknownItem {
        text: (*first).to_owned(),
    })
}

/// The item `text` names when it is an item number written as the harness writes it (`1.1`, not `01.1`).
fn item_of(text: &str) -> Option<ItemId> {
    text.parse::<ItemId>().ok().filter(|item| item.to_string() == text)
}

/// The item whose part `text` names: an item number and one lowercase letter (`1.1a`), as parts are written.
fn part_of(text: &str) -> Option<ItemId> {
    let letter = text.chars().last().filter(char::is_ascii_lowercase)?;
    item_of(text.strip_suffix(letter)?)
}

/// Whether the author of a refused line is told again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Telling {
    /// It is sent the text of the refusal.
    Tell,
    /// The refusal is only recorded: the author has been told as often as it will be, and its own status decides.
    LeaveToStatus,
}

/// Whether the author is told of its `refused`th refusal in a row when a proposal is corrected `limit` times (`[split]
/// corrections`). It is always told once, also when the configuration corrects nothing: a coordinator that is never told
/// why would repeat the line.
#[must_use]
pub fn telling(refused: u32, limit: u32) -> Telling {
    if refused <= limit.max(1) {
        Telling::Tell
    } else {
        Telling::LeaveToStatus
    }
}

/// Whether the text of a refusal reached the bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The bus took the message.
    Delivered,
    /// The bus did not.
    Failed,
}

/// How the run that made the refused line ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// With `STATUS: SLEEPING`: nothing runs the coordinator again but a message or the harness.
    Sleeping,
    /// With another status, which is acted on as it is.
    Other,
}

/// What follows the refusal besides the run's own ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// The run's own ending decides; a message on the bus wakes a coordinator that sleeps.
    KeepStatus,
    /// The coordinator runs again: it sleeps and could not be told, so no message will wake it.
    Queue,
}

/// What follows a refusal that was meant to be told: the run's own status stands, except that a sleeping coordinator the bus
/// could not tell is run again.
#[must_use]
pub fn wake_after(sent: Sent, ending: Ending) -> Wake {
    match (sent, ending) {
        (Sent::Failed, Ending::Sleeping) => Wake::Queue,
        (Sent::Delivered, Ending::Sleeping | Ending::Other) | (Sent::Failed, Ending::Other) => Wake::KeepStatus,
    }
}

#[cfg(test)]
mod tests;
