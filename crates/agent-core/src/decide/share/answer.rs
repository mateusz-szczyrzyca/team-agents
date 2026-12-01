//! The answers of shares in the final message of a member: the `SHARE: <id>` lines the daemon reads after a run.

use crate::task_list::ShareId;

/// The text that starts a line naming a share answered in a final message.
const ANSWER_PREFIX: &str = "SHARE:";

/// The shares a member's final message names as answered: its lines `SHARE: <id>`, in the order written, with the
/// surrounding white space ignored. `SHARE: none`, a line whose id does not parse and a missing message name no share.
///
/// The answer is read from the message only; the text of the answer is the member's file, read by the daemon.
#[must_use]
pub fn answered_shares(message: Option<&str>) -> Vec<ShareId> {
    message
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| line.trim().strip_prefix(ANSWER_PREFIX))
        // Specified behaviour: a line whose id does not parse, `SHARE: none` among them, names no share and is not an
        // error of the member, so the message goes on without it.
        .filter_map(|id| id.trim().parse::<ShareId>().ok())
        .collect()
}

#[cfg(test)]
mod tests;
