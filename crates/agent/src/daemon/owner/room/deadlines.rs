//! The owner's judgement of open supervisor proposals at their deadlines: an unresolved one is told to the human once.
use std::time::Duration;

use agent_core::decide::agreement;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::state::{Proposal, ProposalId, Timestamp, Vote};
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::notify::MAX_BODY_BYTES;
use agent_runtime::process::error_chain;

use super::voting::vote_prefix;
use super::{Owner, OwnerError};
use crate::daemon::owner::disk::{Delivery, NotDelivered};

/// Bytes of the notice body kept for its text: the template, the names and the command.
const NOTICE_TEXT_BYTES: usize = 8 * 1024;

/// Bytes of the notice body that all the reasons may take together; the notification limit is [`MAX_BODY_BYTES`].
const NOTICE_REASON_BYTES: usize = MAX_BODY_BYTES - NOTICE_TEXT_BYTES;

/// Unresolved proposals the human is told about in one judgement. A notification command that hangs holds the owner's
/// loop for its whole timeout per notice, so the others wait for the next tick.
const NOTICES_PER_JUDGEMENT: usize = 1;

/// How long one judgement waits for the notice it sends, the notification command included. The notifier bounds a command
/// at 30 seconds, and the owner's loop must not wait that long: the command is stopped at this limit by the capture
/// (its process group is killed and reaped), and the notice counts as sent because its file is written.
const NOTICE_DELIVERY_BUDGET: Duration = Duration::from_secs(5);

/// A delivery that takes longer than this backs the judgements off, even when its command succeeded: a command that
/// finishes just under the budget would otherwise hold the owner's loop at every tick of a backlog. Half the budget.
const NOTICE_SLOW_DELIVERY: Duration = Duration::from_millis(2_500);

/// Judgements that skip the delivery after a command was stopped at its budget: about one minute at the daemon's
/// five-second tick, so a hanging command holds the owner for one budget per minute instead of per tick.
const NOTICE_RETRY_JUDGEMENTS: u32 = 12;

/// Largest reason the room keeps, in bytes: a reason is never longer than the room's own limit.
const MAX_REASON_BYTES: usize = 16 * 1024;

/// What a shortened reason ends with: the full reasons are shown by `agent proposals`.
const SHORTENED_NOTE: &str = " [shortened: agent proposals shows the whole reason]";

/// Bytes of one vote line besides its name and quoted reason: `- `, the space before the quote, the line break and the
/// shortened note, which a cut reason adds after its quotes. The quotes are in the reason's own budget.
const VOTE_LINE_FRAME_BYTES: usize = 4 + SHORTENED_NOTE.len();

/// Bytes the vote lines may take together in the notice body; the votes past them are counted in one line instead, so
/// that a notice with many supervisors still fits the notification limit.
const NOTICE_VOTE_BYTES: usize = NOTICE_REASON_BYTES / 2;

/// Bytes kept for the line that counts the votes the notice does not list: its text and a count of at most 20 digits.
const HIDDEN_VOTES_LINE_BYTES: usize = 128;

/// Bytes one vote line takes in the notice, its reason's quoted text excluded.
fn vote_line_bytes(vote: &Vote) -> usize {
    vote_prefix(vote).len().saturating_add(VOTE_LINE_FRAME_BYTES)
}

/// How many of `votes` the notice lists: all of them when their lines fit in [`NOTICE_VOTE_BYTES`], otherwise the
/// longest prefix whose lines and the line that counts the rest fit in it.
fn listed_votes(votes: &[Vote]) -> usize {
    let all = votes
        .iter()
        .fold(0_usize, |total, vote| total.saturating_add(vote_line_bytes(vote)));
    if all <= NOTICE_VOTE_BYTES {
        return votes.len();
    }
    let mut total = 0_usize;
    let mut listed = 0_usize;
    for vote in votes {
        total = total.saturating_add(vote_line_bytes(vote));
        if total.saturating_add(HIDDEN_VOTES_LINE_BYTES) > NOTICE_VOTE_BYTES {
            break;
        }
        listed = listed.saturating_add(1);
    }
    listed
}

/// The bytes one reason may take in the notice when `reasons` reasons share what the vote lines leave of the body.
/// `line_bytes` is what the vote lines take besides the reasons, so the whole body stays within its limit.
fn reason_budget(line_bytes: usize, reasons: usize) -> usize {
    NOTICE_REASON_BYTES
        .saturating_sub(line_bytes)
        .checked_div(reasons)
        .unwrap_or(0)
        .min(MAX_REASON_BYTES)
}

/// `reason` as a quoted text, in the form `Debug` gives it, cut so that the quoted text takes at most `limit` bytes.
fn quoted_within(reason: &str, limit: usize) -> String {
    let mut quoted = String::from("\"");
    let mut cut = false;
    for ch in reason.chars() {
        let escaped = match ch {
            '\'' => "'".to_owned(),
            _ => ch.escape_debug().to_string(),
        };
        // The closing quote takes a byte of the limit too.
        if quoted.len().saturating_add(escaped.len()).saturating_add(1) > limit {
            cut = true;
            break;
        }
        quoted.push_str(&escaped);
    }
    quoted.push('"');
    if cut {
        quoted.push_str(SHORTENED_NOTE);
    }
    quoted
}

/// `text` cut to at most `limit` bytes on a character boundary, with the note when it is cut.
fn shortened(text: &str, limit: usize) -> String {
    let mut kept = String::new();
    for ch in text.chars() {
        if kept.len().saturating_add(ch.len_utf8()) > limit {
            kept.push_str(SHORTENED_NOTE);
            return kept;
        }
        kept.push(ch);
    }
    kept
}

/// Why the human's notice of an unresolved proposal cannot be written.
#[derive(Debug, thiserror::Error)]
enum NoticeError {
    /// The values of the notice's template are not valid.
    #[error("cannot build the variables of the proposal notice")]
    Variables(#[source] VariablesError),
    /// The notice's template cannot be rendered with its values.
    #[error("cannot render the proposal notice")]
    Render(#[source] RenderTextError),
}

impl Owner {
    /// Judges every open proposal at `now` and acts on it: an agreed one runs, a dropped one is dropped, and an
    /// unresolved one is told to the human once.
    ///
    /// A proposal is open until a human's decision or a recorded settlement ends it. Runs and drops are not held back by
    /// the notices: they are made in every judgement. The lead is read at each proposal's opening, the time its
    /// objection period started. A proposal handed to the human is never run here.
    /// At most [`NOTICES_PER_JUDGEMENT`] notices whose command ran are sent per call; a notice that could not be written
    /// does not count, so the next unresolved proposal is tried. While the notices wait after a slow command, no notice
    /// is sent, but the runs and drops still are.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved; the proposal is then judged again at the next tick.
    pub(in crate::daemon::owner) async fn expire_proposals(&mut self, now: Timestamp) -> Result<(), OwnerError> {
        let notices_wait = self.notice_retry_skips > 0;
        if notices_wait {
            self.notice_retry_skips = self.notice_retry_skips.saturating_sub(1);
        }
        let announced = self.parts.state.proposal_escalations().to_vec();
        let mut runs: Vec<Proposal> = Vec::new();
        let mut drops: Vec<Proposal> = Vec::new();
        let mut unresolved: Vec<Proposal> = Vec::new();
        for proposal in self.parts.state.proposals() {
            if self.settled(proposal) || announced.contains(&proposal.id) {
                continue;
            }
            match self.verdict(proposal, None, now, proposal.at)? {
                agreement::Outcome::Run => runs.push(proposal.clone()),
                agreement::Outcome::Drop => drops.push(proposal.clone()),
                agreement::Outcome::Unresolved => unresolved.push(proposal.clone()),
                // Still open: more time or votes are needed, so the proposal is left as it is.
                agreement::Outcome::Wait => {}
            }
        }
        for proposal in &runs {
            self.run_at_deadline(proposal).await?;
        }
        for proposal in &drops {
            self.drop_at_deadline(proposal).await?;
        }
        if notices_wait {
            return Ok(());
        }
        let mut notices_sent = 0_usize;
        for proposal in &unresolved {
            if notices_sent >= NOTICES_PER_JUDGEMENT {
                break;
            }
            if self.announce_unresolved(proposal).await? {
                notices_sent = notices_sent.saturating_add(1);
            }
        }
        Ok(())
    }

    /// Sends the human the notice of `proposal`, then records that it was announced.
    ///
    /// Returns whether the notice's command ran (the notice was sent, or its command was stopped at the budget), which
    /// spends the judgement's notice budget. A notice that cannot be written or whose command failed without running
    /// returns `false`, so the next unresolved proposal is tried at once; it is sent again at a later judgement.
    /// The announcement is saved right after, so a restart does not send it again. When that save fails the announcement
    /// stays in memory, and the next save of the state writes it: this process does not send the notice twice.
    async fn announce_unresolved(&mut self, proposal: &Proposal) -> Result<bool, OwnerError> {
        let (title, body) = match self.unresolved_notice(proposal) {
            Ok(notice) => notice,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    proposal = %proposal.id,
                    error = %error_chain(&error),
                    "the notice of an unresolved proposal cannot be written"
                );
                return Ok(false);
            }
        };
        let started = tokio::time::Instant::now();
        let delivery = self
            .try_deliver_within(&title, &body, "proposal notice", NOTICE_DELIVERY_BUDGET)
            .await;
        if started.elapsed() > NOTICE_SLOW_DELIVERY {
            self.notice_retry_skips = NOTICE_RETRY_JUDGEMENTS;
        }
        let ran = match delivery {
            Ok(Delivery::Sent) => true,
            // The file is written and the command was stopped at the budget: the notice counts as sent, so it is not
            // written again. The judgements that follow wait before they try another notice, so that a hanging command
            // holds the owner's loop for one budget per retry interval.
            Ok(Delivery::TimedOut) => {
                self.notice_retry_skips = NOTICE_RETRY_JUDGEMENTS;
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    proposal = %proposal.id,
                    "the notification command of an unresolved proposal was stopped at its budget; the notice counts as sent"
                );
                true
            }
            // The cause was logged where it happened: the proposal stays open and is judged again at the next tick.
            Err(NotDelivered) => return Ok(false),
        };
        let mut announced = self.parts.state.proposal_escalations().to_vec();
        announced.push(proposal.id.clone());
        self.parts.state.set_proposal_escalations(announced);
        self.save().await?;
        self.record_handoff(&proposal.id).await;
        Ok(ran)
    }

    /// Records in the room that `id` waits for the human. The entry names no vote: the votes of an open proposal are
    /// blind to the supervisors, who read the room. A room entry that cannot be written is logged: the notice was sent.
    async fn record_handoff(&mut self, id: &ProposalId) {
        let text = format!("proposal {id} waits for the human: the supervisors did not agree by its deadline");
        match self.record_room_action(&text).await {
            Ok(Ok(_)) => {}
            Ok(Err(failure)) => tracing::warn!(
                proposal = %id,
                message = %failure.message,
                "the handoff cannot be written to the room; the human was notified"
            ),
            Err(error) => tracing::warn!(
                proposal = %id,
                error = %error_chain(&error),
                "the handoff cannot be written to the room; the human was notified"
            ),
        }
    }

    /// The title and the body of the human's notice of an unresolved `proposal`: the first line of the rendered text is
    /// its title, and the body names every vote with its reason and the command to decide.
    fn unresolved_notice(&self, proposal: &Proposal) -> Result<(String, String), NoticeError> {
        // The vote lines take their own bytes first, and the votes past their share are counted in one line, so the body
        // stays within its limit however many supervisors voted. Every listed reason counts once, with the proposal's own.
        let listed = listed_votes(&proposal.votes);
        let hidden = proposal.votes.len().saturating_sub(listed);
        let line_bytes = proposal
            .votes
            .iter()
            .take(listed)
            .fold(0_usize, |total, vote| total.saturating_add(vote_line_bytes(vote)))
            .saturating_add(if hidden > 0 { HIDDEN_VOTES_LINE_BYTES } else { 0 });
        let limit = reason_budget(line_bytes, listed.saturating_add(1));
        let mut lines: Vec<String> = proposal
            .votes
            .iter()
            .take(listed)
            .map(|vote| format!("- {} {}", vote_prefix(vote), quoted_within(vote.reason.as_str(), limit)))
            .collect();
        if hidden > 0 {
            lines.push(format!(
                "- {hidden} more votes not listed: agent proposals shows them all"
            ));
        }
        let votes = if lines.is_empty() {
            "none".to_owned()
        } else {
            lines.join("\n")
        };
        let values = [
            ("proposal", proposal.id.to_string()),
            ("by", proposal.by.to_string()),
            ("command", proposal.command.name().to_owned()),
            ("reason", shortened(proposal.reason.as_str(), limit)),
            ("votes", votes),
        ]
        .into_iter()
        .try_fold(Variables::new(), |values, (name, value)| values.with(name, value))
        .map_err(NoticeError::Variables)?;
        let rendered = self
            .parts
            .texts
            .render(HarnessPrompt::NoticeProposalUnresolved, &values)
            .map_err(NoticeError::Render)?;
        let (title, body) = rendered.split_once('\n').unwrap_or((rendered.as_str(), ""));
        Ok((title.trim().to_owned(), body.trim().to_owned()))
    }
}
