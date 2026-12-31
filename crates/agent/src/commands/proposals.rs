//! Validated voting requests and the daemon's authenticated proposal view.
use super::{control::CLIENT, status::kind_of};
use crate::client::{ClientError, Connection};
use agent_core::protocol::{Command, Reply};
use agent_core::state::{InvalidRoomText, ProposalId};
use clap::{Args, ValueEnum};
use std::io::{self, Write};

/// Arguments accepted by `agent vote`.
#[derive(Debug, Args)]
pub(crate) struct VoteArgs {
    /// The proposal to vote on, in P-N form.
    proposal: ProposalId,
    /// Whether this change should run.
    yes: Choice,
    /// The explanation, limited to 16 KiB before connecting.
    #[arg(long)]
    reason: String,
}
/// The two accepted command-line decisions.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum Choice {
    /// Approve the proposed change.
    Yes,
    /// Reject the proposed change.
    No,
}
/// Why a voting command failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProposalsError {
    /// The explanation cannot be represented in the protocol.
    #[error(transparent)]
    Text(#[from] InvalidRoomText),
    /// The daemon refused or could not be reached.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The daemon returned a different reply.
    #[error("the daemon answered with {0}, not proposals")]
    Reply(&'static str),
    /// A retained request cannot be displayed.
    #[error("cannot encode the proposed request")]
    Encode(#[from] serde_json::Error),
    /// The output could not be written.
    #[error("cannot write the proposal output")]
    Output(#[from] io::Error),
}
impl VoteArgs {
    /// Validates the reason before any socket operation; the id printed afterwards is the one the command names.
    ///
    /// # Errors
    /// Returns [`ProposalsError::Text`] for an oversized reason.
    pub(crate) fn validated(self) -> Result<ValidVote, ProposalsError> {
        let id = self.proposal.clone();
        let command = Command::Vote {
            proposal: self.proposal,
            yes: matches!(self.yes, Choice::Yes),
            reason: self.reason.try_into()?,
        };
        Ok(ValidVote { id, command })
    }
}

/// A vote that passed validation: the proposal it names and the request that carries it, built together so the two
/// cannot disagree.
#[derive(Debug)]
pub(crate) struct ValidVote {
    /// The proposal the request votes on, printed once the daemon has recorded the vote.
    id: ProposalId,
    /// The request sent to the daemon.
    command: Command,
}
/// Sends a vote and acknowledges its recording, including when approval starts a request.
///
/// # Errors
/// Returns [`ProposalsError`] for daemon or output failures.
pub(crate) async fn vote(
    connection: &mut Connection,
    vote: ValidVote,
    out: &mut impl Write,
) -> Result<(), ProposalsError> {
    // A human approval runs the proposed command before it answers, so the wait is the one that command takes.
    connection.request_until_answered(CLIENT, vote.command).await?;
    writeln!(out, "voted {}", vote.id)?;
    out.flush()?;
    Ok(())
}
/// Prints only the view already filtered by the daemon for this reader.
///
/// # Errors
/// Returns [`ProposalsError`] for daemon, encoding or output failures.
pub(crate) async fn list(connection: &mut Connection, out: &mut impl Write) -> Result<(), ProposalsError> {
    let reply = connection.request(CLIENT, Command::Proposals).await?;
    let Reply::Proposals { proposals } = reply else {
        return Err(ProposalsError::Reply(kind_of(&reply)));
    };
    for view in proposals {
        let proposal = view.proposal;
        let command = serde_json::to_string(&proposal.command)?;
        let outcome = if view.resolved { "resolved" } else { "open" };
        writeln!(
            out,
            "{} by {}: {command}; {outcome}; {} missing",
            proposal.id, proposal.by, view.missing
        )?;
        for vote in proposal.votes {
            let author = String::from(vote.by);
            let choice = if vote.yes { "yes" } else { "no" };
            writeln!(out, "  {author}: {choice} — {}", vote.reason.as_str())?;
        }
    }
    out.flush()?;
    Ok(())
}
