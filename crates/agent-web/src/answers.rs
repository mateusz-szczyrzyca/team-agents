//! Validated dashboard verdicts and the bounded, single-request daemon socket client.

use std::num::NonZeroU32;
use std::time::Duration;

use agent_core::config::TailscaleLogin;
use agent_core::ids::TaskId;
use agent_core::protocol::{
    AnswerInput, AnswerList, AnswerRequest, Client, Command, ControlToken, Frame, Outcome, Reply, Request, RequestId,
};
use agent_core::questions::{QuestionsFile, Verdict};
use agent_runtime::store::Home;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::answer_form::{Fields, option, recommended};

/// Maximum encoded form size accepted by the answer route.
pub(crate) const MAX_FORM_BYTES: usize = 65536;

/// Maximum time spent connecting to the daemon.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The default for the maximum time spent writing the request and receiving its answer.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// A control acknowledgement or refusal must fit in 64 KiB, including its newline.
const MAX_REPLY_BYTES: usize = 65536;
/// Maximum owner-token file size in bytes; daemon-generated hexadecimal credentials need only 64.
const MAX_TOKEN_BYTES: u16 = 4096;

/// A form cannot provide a complete, structurally valid answer list.
#[derive(Debug, thiserror::Error)]
pub(crate) enum InvalidAnswer {
    /// A question has neither a selected option nor text.
    #[error("question {0} has no answer")]
    Missing(NonZeroU32),
    /// The submitted option is absent from the source question.
    #[error("question {0} has an unknown option")]
    Option(NonZeroU32),
    /// Answer text would introduce question-file structure.
    #[error("question {number} has invalid answer text")]
    Text {
        /// The question containing the invalid answer.
        number: NonZeroU32,
        /// The structural line refused by the core parser.
        source: agent_core::questions::StructuralLine,
    },
    /// The protocol cannot carry this many answers.
    #[error("the questions file cannot be answered in one request")]
    List(#[from] agent_core::protocol::AnswerListError),
}

/// Builds one verdict per question before opening a socket.
///
/// # Errors
/// [`InvalidAnswer`] for missing answers, foreign options, structural text or an oversized answer list.
pub(crate) fn verdicts(file: &QuestionsFile, fields: &Fields) -> Result<AnswerList, InvalidAnswer> {
    let mut answers = Vec::new();
    for entry in file.entries() {
        let number = entry.number();
        let selected = fields
            .get(&format!("q{number}"))
            .map(String::as_str)
            .filter(|value| !value.is_empty());
        let text = fields.get(&format!("text{number}")).map_or("", String::as_str).trim();
        let letter = match selected {
            Some(value) => {
                let mut chars = value.chars();
                let letter = chars.next().ok_or(InvalidAnswer::Option(number))?;
                if chars.next().is_some()
                    || !entry
                        .body()
                        .lines()
                        .any(|line| option(line).is_some_and(|(key, _)| key == letter))
                {
                    return Err(InvalidAnswer::Option(number));
                }
                Some(letter)
            }
            None => None,
        };
        let answer = match (letter, text.is_empty()) {
            (Some(letter), true) if recommended(entry) == Some(letter) => "ok".to_owned(),
            (Some(letter), true) => format!("{letter})"),
            (Some(letter), false) => format!("{letter}) — {text}"),
            (None, false) => text.to_owned(),
            (None, true) => return Err(InvalidAnswer::Missing(number)),
        };
        let verdict = Verdict::from_text(&answer)
            .map_err(|source| InvalidAnswer::Text { number, source })?
            .ok_or(InvalidAnswer::Missing(number))?;
        answers.push(AnswerInput {
            question: number,
            verdict,
        });
    }
    Ok(AnswerList::try_from(answers)?)
}

/// The daemon either accepted the answer or gave a user-facing refusal.
#[derive(Debug)]
pub(crate) enum Submission {
    /// All verdicts were recorded by the daemon.
    Accepted,
    /// The form must remain editable with this message.
    Refused(String),
}

/// The daemon socket did not produce a valid answer acknowledgement.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DaemonError {
    /// The owner's credential exists but cannot be read.
    #[error("cannot read the owner's control token at {path:?}")]
    Token {
        /// Credential file being read.
        path: std::path::PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// A socket operation failed.
    #[error("cannot exchange the dashboard answer with the daemon")]
    Io(#[from] std::io::Error),
    /// The connect or response deadline expired.
    #[error("the daemon did not answer within the deadline")]
    Timeout(#[from] tokio::time::error::Elapsed),
    /// The outgoing protocol request could not be encoded.
    #[error("cannot encode the dashboard answer")]
    Encode(#[from] agent_core::protocol::EncodeError),
    /// The response was not a supported protocol frame.
    #[error("cannot decode the daemon answer")]
    Protocol(#[from] agent_core::protocol::ProtocolError),
    /// The frame was oversized, incomplete, mismatched or not an Answer acknowledgement.
    #[error("unexpected daemon answer")]
    Unexpected,
}

/// Sends a single Answer and returns either acceptance or the daemon's refusal message; the request and its reply
/// have `answer_timeout` together once the connection is made.
///
/// # Errors
/// [`DaemonError`] for credential-file, socket, timeout, encoding or response-protocol failures.
pub(crate) async fn send(
    home: &Home,
    login: TailscaleLogin,
    answer: AnswerRequest,
    answer_timeout: Duration,
) -> Result<Submission, DaemonError> {
    let task = answer.task.clone();
    match exchange(home, login, Command::Answer(answer), answer_timeout).await? {
        Outcome::Ok {
            reply: Reply::Applied { tasks: applied },
        } if applied.contains(&task) => Ok(Submission::Accepted),
        Outcome::Ok { .. } => Err(DaemonError::Unexpected),
        Outcome::Error { error } => Ok(Submission::Refused(error.message)),
    }
}

/// Sends one dashboard command over `agent.sock`, with the owner's control token and the
/// `login`'s client identity, and answers the daemon's outcome.
///
/// # Errors
/// [`DaemonError`] when the credential file cannot be read, the socket does not connect within its
/// bound, the exchange times out, or the answer is not a protocol line addressed to this request.
pub(crate) async fn exchange(
    home: &Home,
    login: TailscaleLogin,
    command: Command,
    deadline: Duration,
) -> Result<Outcome, DaemonError> {
    let mut request = Request::new(RequestId(1), Client::Dashboard { login }, command);
    request.token = owner_token(home).await?;
    let line = request.to_line()?;
    let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(home.socket_file())).await??;
    tokio::time::timeout(deadline, async {
        stream.write_all(line.as_bytes()).await?;
        let mut line = String::new();
        // One byte past the limit tells an oversized reply from one exactly at it.
        let limit = u64::try_from(MAX_REPLY_BYTES)
            .map_err(std::io::Error::other)?
            .saturating_add(1);
        BufReader::new(stream).take(limit).read_line(&mut line).await?;
        if line.len() > MAX_REPLY_BYTES || !line.ends_with('\n') {
            return Err(DaemonError::Unexpected);
        }
        let Frame::Response(response) = Frame::from_line(&line)? else {
            return Err(DaemonError::Unexpected);
        };
        if response.id != request.id {
            return Err(DaemonError::Unexpected);
        }
        Ok(response.result)
    })
    .await?
}

/// Reads the current owner's credential; absence keeps requests compatible with legacy daemons.
/// Reads the current owner's credential; absence keeps requests compatible with legacy daemons.
pub(crate) async fn owner_token(home: &Home) -> Result<Option<ControlToken>, DaemonError> {
    let path = home.root().join("control.token");
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(DaemonError::Token { path, source }),
    };
    let mut value = String::new();
    file.take(u64::from(MAX_TOKEN_BYTES).saturating_add(1))
        .read_to_string(&mut value)
        .await
        .map_err(|source| DaemonError::Token {
            path: path.clone(),
            source,
        })?;
    if value.len() > usize::from(MAX_TOKEN_BYTES) {
        return Err(DaemonError::Token {
            path,
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "control token exceeds 4096 bytes"),
        });
    }
    Ok(Some(ControlToken::new(value)))
}

/// A questions file read from the canonical task path, bounded before parsing.
///
/// # Errors
/// I/O errors include missing files, non-UTF-8 data and a file over the core size limit.
pub(crate) async fn read(home: &Home, task: &TaskId, number: NonZeroU32) -> Result<String, std::io::Error> {
    let file = tokio::fs::File::open(home.questions_file(task, number)).await?;
    let mut text = String::new();
    file.take(
        u64::try_from(agent_core::questions::MAX_QUESTIONS_BYTES)
            .map_err(std::io::Error::other)?
            .saturating_add(1),
    )
    .read_to_string(&mut text)
    .await?;
    if text.len() > agent_core::questions::MAX_QUESTIONS_BYTES {
        return Err(std::io::Error::other("questions file is too large"));
    }
    Ok(text)
}

/// Malformed percent encoding or UTF-8 cannot become answer text.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FormError {
    /// A percent escape was incomplete or contained non-hexadecimal characters.
    #[error("invalid form encoding")]
    Escape,
    /// Decoded fields must be UTF-8.
    #[error("form fields must be UTF-8")]
    Utf8(#[from] std::string::FromUtf8Error),
    /// Repeated fields are ambiguous and cannot silently override an answer.
    #[error("duplicate answer field")]
    Duplicate,
}

/// Decodes the bounded application/x-www-form-urlencoded body without a new dependency.
///
/// # Errors
/// [`FormError`] for malformed escapes, non-UTF-8 values or repeated field names.
pub(crate) fn fields(body: &[u8]) -> Result<Fields, FormError> {
    let mut fields = Fields::new();
    for pair in body.split(|byte| *byte == b'&').filter(|pair| !pair.is_empty()) {
        let mut parts = pair.splitn(2, |byte| *byte == b'=');
        let key = decode(parts.next().ok_or(FormError::Escape)?)?;
        let value = decode(parts.next().map_or(&[][..], |bytes| bytes))?;
        if fields.insert(key, value).is_some() {
            return Err(FormError::Duplicate);
        }
    }
    Ok(fields)
}

/// Percent-decodes one field, preserving Unicode and the form encoding's plus-as-space rule.
fn decode(encoded: &[u8]) -> Result<String, FormError> {
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut input = encoded.iter().copied();
    while let Some(byte) = input.next() {
        bytes.push(match byte {
            b'+' => b' ',
            b'%' => {
                let high = char::from(input.next().ok_or(FormError::Escape)?)
                    .to_digit(16)
                    .ok_or(FormError::Escape)?;
                let low = char::from(input.next().ok_or(FormError::Escape)?)
                    .to_digit(16)
                    .ok_or(FormError::Escape)?;
                u8::try_from(high.saturating_mul(16).saturating_add(low)).map_err(|_out_of_range| FormError::Escape)?
            }
            other => other,
        });
    }
    Ok(String::from_utf8(bytes)?)
}

#[cfg(test)]
mod tests;
