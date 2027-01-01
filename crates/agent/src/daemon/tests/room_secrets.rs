//! Characterization coverage for secret registration during actual daemon startup.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;

use agent_core::log::LogEvent;
use agent_core::protocol::{ControlToken, Frame, Outcome, Request, RequestId, RoomRequest};
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind};
use agent_runtime::history::Reader;

use super::*;

/// Invented values covering every secret source supported by secrets.toml.
const SECRETS: &str = r#"github_token = "invented-github-value"
github_read_token = "invented-read-value"
[agent_env]
MODEL_KEY = "invented-model-value"
[account_env.example]
ACCOUNT_KEY = "invented-account-value"
[notification_env]
NOTICE_KEY = "invented-notice-value"
[stage_tokens]
build = "invented-stage-value"
"#;

/// Starts an empty daemon so no model CLI is launched.
async fn setup() -> io::Result<Fixture> {
    let mut fixture = Fixture::new(&State::new(), 3, "done");
    fs::write(
        fixture.home.config_file(),
        format!(
            "{}\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n",
            config(3)
        ),
    )?;
    fs::write(fixture.home.secrets_file(), SECRETS)?;
    fs::set_permissions(fixture.home.secrets_file(), fs::Permissions::from_mode(0o600))?;
    fixture.start().await;
    // A successful read means both listeners are bound and serving requests.
    let owner_token = fs::read_to_string(fixture.home.root().join("control.token"))?;
    let mut human = connect(&fixture.home.socket_file()).await?;
    assert_eq!(
        request(&mut human, owner_token.trim(), RoomRequest::Read { since: None }).await?,
        Outcome::Ok {
            reply: Reply::Room {
                entries: vec![],
                more: false,
            }
        }
    );
    Ok(fixture)
}

/// Connects to either authenticated socket using the existing raw test connection.
async fn connect(path: &Path) -> io::Result<RawConnection> {
    let deadline = Instant::now() + PATIENCE;
    let stream = loop {
        match tokio::net::UnixStream::connect(path).await {
            Ok(stream) => break stream,
            Err(error)
                if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
                    && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => return Err(error),
        }
    };
    let (reader, writer) = stream.into_split();
    Ok(RawConnection {
        reader: tokio::io::BufReader::new(reader),
        writer,
    })
}

/// Sends one authenticated request without inheriting the running agent's client environment.
async fn request(connection: &mut RawConnection, token: &str, action: RoomRequest) -> io::Result<Outcome> {
    let mut request = Request::new(RequestId(1), Client::Cli, Command::Room(action));
    request.token = Some(ControlToken::new(token.to_owned()));
    let line = request.to_line().map_err(io::Error::other)?;
    crate::lines::write_line(&mut connection.writer, &line)
        .await
        .map_err(io::Error::other)?;
    let line = tokio::time::timeout(PATIENCE, crate::lines::read_line(&mut connection.reader, 1 << 24))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "room response missing"))?;
    let frame = Frame::from_line(&line).map_err(io::Error::other)?;
    let Frame::Response(response) = frame else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected room event"));
    };
    assert_eq!(response.id, RequestId(1));
    Ok(response.result)
}

/// Checks both writers and readers, the saved state, and the complete history entry.
async fn check_masking(mut fixture: Fixture, text: &str, masked: &str) -> io::Result<()> {
    let owner_token = fs::read_to_string(fixture.home.root().join("control.token"))?;
    let supervisor_token = fs::read_to_string(fixture.home.root().join("supervisors/alpha/token"))?;
    let mut human = connect(&fixture.home.socket_file()).await?;
    let mut supervisor = connect(&fixture.home.supervisor_socket_file()).await?;
    let say = RoomRequest::Say {
        supervisor: None,
        text: text.to_owned().try_into().map_err(io::Error::other)?,
        reply_to: None,
        request: None,
    };
    let post = RoomRequest::Post {
        text: text.to_owned().try_into().map_err(io::Error::other)?,
        reply_to: None,
        request: None,
    };
    for (connection, token, action) in [
        (&mut human, owner_token.trim(), say),
        (&mut supervisor, supervisor_token.trim(), post),
    ] {
        assert_eq!(
            request(connection, token, action).await?,
            Outcome::Ok {
                reply: Reply::Applied {
                    tasks: vec![],
                    entry: None,
                }
            }
        );
    }
    let authors = [
        RoomAuthor::Human { login: None },
        RoomAuthor::Supervisor("alpha".parse().map_err(io::Error::other)?),
    ];
    let expected: Vec<RoomEntry> = authors
        .into_iter()
        .zip(["M-1", "M-2"])
        .map(|(from, id)| {
            Ok(RoomEntry {
                id: id.parse().map_err(io::Error::other)?,
                at: at(0),
                from,
                kind: RoomKind::Message,
                text: masked.to_owned().try_into().map_err(io::Error::other)?,
                to: None,
                reply_to: None,
            })
        })
        .collect::<io::Result<_>>()?;
    for (connection, token) in [
        (&mut human, owner_token.trim()),
        (&mut supervisor, supervisor_token.trim()),
    ] {
        assert_eq!(
            request(connection, token, RoomRequest::Read { since: None }).await?,
            Outcome::Ok {
                reply: Reply::Room {
                    entries: expected.clone(),
                    more: false
                }
            }
        );
    }
    assert_eq!(fixture.state().room(), expected);
    fixture.stop().await.map_err(io::Error::other)?;
    assert_eq!(fixture.state().room(), expected);
    let rows = Reader::open(&fixture.home.history_file())
        .map_err(io::Error::other)?
        .daemon_logs()
        .map_err(io::Error::other)?;
    let room_rows: Vec<_> = rows.iter().filter(|row| row.event() == LogEvent::RoomPosted).collect();
    assert_eq!(room_rows.len(), expected.len());
    for (row, entry) in room_rows.into_iter().zip(&expected) {
        assert_eq!(row.message(), masked);
        assert_eq!(
            row.fields(),
            &BTreeMap::from([(
                "entry".to_owned(),
                serde_json::to_value(entry).map_err(io::Error::other)?
            )])
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_github_token_in_a_post_is_masked() -> io::Result<()> {
    let fixture = setup().await?;
    check_masking(fixture,
        "α invented-github-value invented-read-value invented-model-value invented-account-value invented-notice-value invented-stage-value β",
        "α *** *** *** *** *** *** β").await
}

#[tokio::test]
async fn a_text_without_secrets_is_kept_as_it_is() -> io::Result<()> {
    let fixture = setup().await?;
    let text = "Zażółć 世界 **Markdown** [REDACTED] 🚀";
    check_masking(fixture, text, text).await
}

#[tokio::test]
async fn the_control_token_in_a_post_is_masked() -> io::Result<()> {
    let fixture = setup().await?;
    let token = fs::read_to_string(fixture.home.root().join("control.token"))?;
    check_masking(fixture, &format!("α {} β", token.trim()), "α *** β").await
}

#[tokio::test]
async fn a_supervisor_token_in_a_post_is_masked() -> io::Result<()> {
    let fixture = setup().await?;
    let token = fs::read_to_string(fixture.home.root().join("supervisors/alpha/token"))?;
    check_masking(fixture, &format!("α {} β", token.trim()), "α *** β").await
}

#[path = "room_secrets/carrier.rs"]
mod carrier;
