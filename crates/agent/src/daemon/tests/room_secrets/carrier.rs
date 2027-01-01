//! Issued and recovered turn credentials share room redaction.
use super::*;

async fn issue(fixture: &Fixture) -> io::Result<ControlToken> {
    let owner = fs::read_to_string(fixture.home.root().join("control.token"))?;
    let auth = fs::read_to_string(fixture.home.root().join("supervisors/alpha/token"))?;
    let mut human = connect(&fixture.home.socket_file()).await?;
    let mut supervisor = connect(&fixture.home.supervisor_socket_file()).await?;
    assert!(matches!(
        request(
            &mut human,
            owner.trim(),
            RoomRequest::Say {
                supervisor: None,
                text: "opening".to_owned().try_into().map_err(io::Error::other)?,
                reply_to: None,
                request: None,
            }
        )
        .await?,
        Outcome::Ok {
            reply: Reply::Applied { .. }
        }
    ));
    let first = fixture.state().room_turn().expect("queued turn").first().clone();
    match request(
        &mut supervisor,
        auth.trim(),
        RoomRequest::StartTurn { first, started: at(0) },
    )
    .await?
    {
        Outcome::Ok {
            reply: Reply::RoomTurnStarted { credential },
        } => Ok(credential),
        other => Err(io::Error::other(format!("expected credential, got {other:?}"))),
    }
}

async fn check(mut fixture: Fixture, credential: ControlToken, pass: bool) -> io::Result<()> {
    let auth = fs::read_to_string(fixture.home.root().join("supervisors/alpha/token"))?;
    let mut supervisor = connect(&fixture.home.supervisor_socket_file()).await?;
    let text = format!("secret {} 世界", credential.expose());
    let action = if pass {
        RoomRequest::CarriedPass {
            reason: text.try_into().map_err(io::Error::other)?,
            turn: credential.clone(),
        }
    } else {
        RoomRequest::CarriedPost {
            text: text.try_into().map_err(io::Error::other)?,
            reply_to: None,
            turn: credential.clone(),
            request: None,
        }
    };
    assert_eq!(
        request(&mut supervisor, auth.trim(), action).await?,
        Outcome::Ok {
            reply: Reply::Applied {
                tasks: vec![],
                entry: None,
            }
        }
    );
    assert!(fixture.state().room_turn().is_none());
    let last = fixture.state().room().last().expect("completion").clone();
    assert!(!last.text.as_str().contains(credential.expose()));
    assert!(last.text.as_str().contains("secret *** 世界"));
    fixture.stop().await.map_err(io::Error::other)?;
    let reader = Reader::open(&fixture.home.history_file()).map_err(io::Error::other)?;
    let page = reader
        .room_context_page(&"M-1".parse().map_err(io::Error::other)?, &last.id, None)
        .map_err(io::Error::other)?;
    assert_eq!(page.context().turn().last(), Some(&last));
    for row in reader.daemon_logs().map_err(io::Error::other)? {
        assert!(!row.message().contains(credential.expose()));
        assert!(
            !serde_json::to_string(row.fields())
                .map_err(io::Error::other)?
                .contains(credential.expose())
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_credential_in_a_post_is_stored_masked() -> io::Result<()> {
    let fixture = setup().await?;
    let credential = issue(&fixture).await?;
    check(fixture, credential, false).await
}

#[tokio::test]
async fn a_recovered_credential_is_masked_after_a_restart() -> io::Result<()> {
    let mut fixture = setup().await?;
    let credential = issue(&fixture).await?;
    fixture.stop().await.map_err(io::Error::other)?;
    fixture.shutdown = tokio_util::sync::CancellationToken::new();
    fixture.start().await;
    check(fixture, credential, true).await
}
