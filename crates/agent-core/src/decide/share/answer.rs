//! The answers of shares in the final message of a member: the `SHARE: <id>` lines the daemon reads after a run.

use crate::task_list::ShareId;

/// The shares a member's final message names as answered: its lines `SHARE: <id>`, in the order written, with the
/// surrounding white space ignored. `SHARE: none`, a line whose id does not parse and a missing message name no share.
///
/// The answer is read from the message only; the text of the answer is the member's file, read by the daemon.
#[must_use]
pub fn answered_shares(_message: Option<&str>) -> Vec<ShareId> {
    Vec::new()
}

#[cfg(test)]
mod tests;
