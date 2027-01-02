//! The write form of the Supervisors' room: `POST /supervisor/say` sends what the human typed on
//! the page to the daemon's control socket, authenticated as the owner and carrying the signed-in
//! Tailscale login, so the daemon keeps a room entry written by `human:<login>`.

use std::time::Duration;

use agent_core::config::TailscaleLogin;
use agent_core::ids::{InvalidName, InvalidRoomRequestId, RoomRequestId, SupervisorName};
use agent_core::protocol::{Command, Outcome, Reply, RoomRequest};
use agent_core::state::{InvalidRoomId, InvalidRoomText, RoomId, RoomText};
use agent_runtime::room_request_id;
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
    /// The form's request field is not a room request identifier.
    #[error(transparent)]
    RequestId(#[from] InvalidRoomRequestId),
    /// The form's `reply_to` field is not a room entry identifier.
    #[error(transparent)]
    ReplyTo(#[from] InvalidRoomId),
}

/// Which Supervisor page form submitted the post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormKind {
    /// The main write form at the bottom of the room.
    Write,
    /// A one-click choice form under a supervisor's `Choose one:` message.
    Choice {
        /// The selected choice line (`<letter>) <text>`), when submitted from the radio form.
        selected: Option<String>,
        /// The trimmed optional note submitted alongside the choice.
        note: String,
    },
}

/// The decoded fields of one filled write form.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SupervisorSay {
    /// The recipient; all supervisors when the form does not name one.
    pub(crate) supervisor: Option<SupervisorName>,
    /// The message, bounded like every room text.
    pub(crate) text: RoomText,
    /// Optional earlier room entry being answered.
    pub(crate) reply_to: Option<RoomId>,
    /// The form's request id: the order being sent, under which a repeat answers the same send
    /// again without writing it twice; `None` when the form carries none.
    pub(crate) request: Option<RoomRequestId>,
    /// Which form submitted this post, so the response swaps back the right markup.
    pub(crate) kind: FormKind,
}

impl SupervisorSay {
    /// Reads the form's fields: `to` names a supervisor or stays empty for all of them, `reply_to`
    /// optionally names the entry being answered, `text` (or `choice` plus optional `note`) carries
    /// the message, and `request` the post's order id.
    ///
    /// # Errors
    /// [`SayError`] for a form the types cannot carry: a missing message, a bad supervisor name, a
    /// bad `reply_to` id, a bad request id or a text over the room's bound.
    pub(crate) fn parse(fields: &Fields) -> Result<Self, SayError> {
        let supervisor = match fields.get("to").map(String::as_str).unwrap_or_default() {
            "" => None,
            name => Some(name.parse::<SupervisorName>()?),
        };
        let reply_to = match fields.get("reply_to").map(String::as_str).unwrap_or_default() {
            "" => None,
            id => Some(id.parse::<RoomId>()?),
        };
        let (text, kind) = if let Some(raw) = fields.get("text") {
            let kind = if reply_to.is_some() {
                FormKind::Choice {
                    selected: None,
                    note: String::new(),
                }
            } else {
                FormKind::Write
            };
            (raw.clone().try_into()?, kind)
        } else if let Some(choice) = fields.get("choice") {
            let choice = choice.trim();
            if choice.is_empty() {
                return Err(SayError::MissingText);
            }
            let note = fields.get("note").map(|value| value.trim()).unwrap_or_default();
            let combined = if note.is_empty() {
                choice.to_owned()
            } else {
                format!("{choice}\n\n{note}")
            };
            (
                combined.try_into()?,
                FormKind::Choice {
                    selected: Some(choice.to_owned()),
                    note: note.to_owned(),
                },
            )
        } else {
            return Err(SayError::MissingText);
        };
        let request = fields
            .get("request")
            .map(String::as_str)
            .map(str::parse::<RoomRequestId>)
            .transpose()?;
        Ok(Self {
            supervisor,
            text,
            reply_to,
            request,
            kind,
        })
    }
}

/// What came of one sent form: the daemon kept the post, or reported why it did not.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Posting {
    /// The daemon kept the message in its room; a `human:<login>` entry exists now.
    Posted,
    /// The daemon did not answer within the deadline: it may still write the post later. The form
    /// is refilled with the text and the request id of the send, so a repeat cannot write it twice.
    NotConfirmed {
        /// The request id the post was sent with.
        request: RoomRequestId,
        /// The text the post was sent with.
        text: RoomText,
    },
    /// The daemon refused the message with its reason, for the dashboard to show the form again.
    Refused(String),
}

/// Sends one posted form to the daemon over its control socket, with the owner's control token and
/// the dashboard client identity of `login`. A form without a request field names a fresh one, so
/// every send from the dashboard is a new order under a repeatable id.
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
    let request = say.request.unwrap_or_else(room_request_id::fresh);
    let command = Command::Room(RoomRequest::Say {
        supervisor: say.supervisor,
        text: say.text.clone(),
        reply_to: say.reply_to,
        request: Some(request.clone()),
    });
    match answers::exchange(home, login, command, deadline).await {
        Ok(Outcome::Ok {
            reply: Reply::Applied { .. },
        }) => Ok(Posting::Posted),
        Ok(Outcome::Ok { .. }) => Err(answers::DaemonError::Unexpected),
        Ok(Outcome::Error { error }) => Ok(Posting::Refused(error.message)),
        // The deadline covered the send: the daemon may still write the order later, so the form is
        // refilled under the same request id instead of being called failed.
        Err(answers::DaemonError::Timeout(_)) => Ok(Posting::NotConfirmed {
            request,
            text: say.text,
        }),
        Err(error) => Err(error),
    }
}
