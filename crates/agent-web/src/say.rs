//! The write form of the Supervisors' room: `POST /supervisor/say` sends what the human typed on
//! the page to the daemon's control socket, authenticated as the owner and carrying the signed-in
//! Tailscale login, so the daemon keeps a room entry written by `human:<login>`.

use std::time::Duration;

use agent_core::config::TailscaleLogin;
use agent_core::ids::{InvalidName, SupervisorName};
use agent_core::protocol::{Command, Outcome, Reply, RoomRequest};
use agent_core::state::{InvalidRoomText, RoomText};
use agent_runtime::store::Home;

use crate::answer_form::Fields;
use crate::answers;

/// The materialized body limit of the form, the design's 16 KiB.
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;

/// Why a filled write form is refused before it reaches the daemon.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SayError {
    /// The form carries no message field.
    #[error("the form needs a message")]
    MissingText,
    /// The message exceeds the room's text bound.
    #[error(transparent)]
    Text(#[from] InvalidRoomText),
    /// The named recipient is not a supervisor identifier.
    #[error(transparent)]
    Name(#[from] InvalidName),
}

/// The decoded fields of one filled write form.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SupervisorSay {
    /// The recipient; all supervisors when the form does not name one.
    pub(crate) supervisor: Option<SupervisorName>,
    /// The message, bounded like every room text.
    pub(crate) text: RoomText,
}

impl SupervisorSay {
    /// Reads the form's fields: `to` names a supervisor or stays empty for all of them, `text`
    /// carries the message.
    ///
    /// # Errors
    /// [`SayError`] for a form the types cannot carry: a missing message, a bad supervisor name or
    /// a text over the room's bound.
    pub(crate) fn parse(fields: &Fields) -> Result<Self, SayError> {
        let supervisor = match fields.get("to").map(String::as_str).unwrap_or_default() {
            "" => None,
            name => Some(name.parse::<SupervisorName>()?),
        };
        let text = fields.get("text").ok_or(SayError::MissingText)?.clone().try_into()?;
        Ok(Self { supervisor, text })
    }
}

/// What came of one sent form: the daemon kept the post, or reported why it did not.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Posting {
    /// The daemon kept the message in its room; a `human:<login>` entry exists now.
    Posted,
    /// The daemon refused the message with its reason, for the dashboard to show the form again.
    Refused(String),
}

/// Sends one posted form to the daemon over its control socket, with the owner's control token and
/// the dashboard client identity of `login`.
///
/// # Errors
/// [`answers::DaemonError`] on credential, socket, timeout or protocol failures; a refused post is
/// a typed [`Posting::Refused`], not an error.
pub(crate) async fn send(
    home: &Home,
    login: TailscaleLogin,
    say: SupervisorSay,
    deadline: Duration,
) -> Result<Posting, answers::DaemonError> {
    let command = Command::Room(RoomRequest::Say {
        supervisor: say.supervisor,
        text: say.text,
        request: None,
    });
    match answers::exchange(home, login, command, deadline).await? {
        Outcome::Ok {
            reply: Reply::Applied { .. },
        } => Ok(Posting::Posted),
        Outcome::Ok { .. } => Err(answers::DaemonError::Unexpected),
        Outcome::Error { error } => Ok(Posting::Refused(error.message)),
    }
}
