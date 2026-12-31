//! Proposal interception uses real socket authentication and persisted state.
use super::*;
use agent_core::protocol::NotifyRequest;
use agent_core::state::{Proposal, Vote};

/// The same valid answer for direct execution and for a stored proposal.
fn answer() -> io::Result<Command> {
    Ok(Command::Answer(AnswerRequest {
        task: task(1),
        number: NonZeroU32::MIN,
        answers: vec![AnswerInput {
            question: NonZeroU32::MIN,
            verdict: Verdict::from_text("ok")
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing verdict"))?,
        }]
        .try_into()
        .map_err(io::Error::other)?,
    }))
}

#[tokio::test]
async fn one_supervisor_acts_at_once() -> io::Result<()> {
    let mut f = setup_single(&solo_state()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    assert_eq!(
        request(&mut socket, Some(&alpha), answer()?).await?,
        Outcome::Ok {
            reply: Reply::Applied { tasks: vec![task(1)] }
        }
    );
    assert_eq!(f.state().proposals(), &[]);
    assert_eq!(member_one(&f.state()).open_question(), None);
    f.stop().await.map_err(io::Error::other)
}

#[tokio::test]
async fn with_two_supervisors_a_change_is_a_proposal() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let command = answer()?;
    let before = f.state();
    let result = request(&mut socket, Some(&alpha), command.clone()).await?;
    assert_eq!(f.state().proposals().len(), 1);
    let reason: agent_core::state::RoomText = String::new().try_into().map_err(io::Error::other)?;
    assert_eq!(
        f.state().proposals(),
        &[Proposal {
            id: "P-1".parse().map_err(io::Error::other)?,
            by: "alpha".parse().map_err(io::Error::other)?,
            command: command.clone(),
            reason: reason.clone(),
            at: at(0),
            votes: vec![Vote {
                by: RoomAuthor::Supervisor("alpha".parse().map_err(io::Error::other)?),
                yes: true,
                reason,
                at: at(0),
            }],
        }]
    );
    assert_eq!(f.state().teams(), before.teams());
    assert_eq!(
        serde_json::to_value(result).map_err(io::Error::other)?,
        serde_json::json!({
            "status": "ok", "reply": { "kind": "proposed", "id": "P-1" }
        })
    );
    let second = request(&mut socket, Some(&alpha), command).await?;
    assert_eq!(
        f.state().proposals().last().map(|p| p.id.to_string()),
        Some("P-2".into())
    );
    assert_eq!(
        serde_json::to_value(second).map_err(io::Error::other)?["reply"]["id"],
        "P-2"
    );
    f.stop().await.map_err(io::Error::other)
}

#[tokio::test]
async fn a_refused_change_makes_no_proposal() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let before = f.state();
    assert!(matches!(
        request(&mut socket, Some(&beta), answer()?).await?,
        Outcome::Error {
            error: agent_core::protocol::Failure {
                kind: FailureKind::Refused,
                ..
            }
        }
    ));
    assert_eq!(f.state().proposals(), &[]);
    assert_eq!(f.state().teams(), before.teams());
    f.stop().await.map_err(io::Error::other)
}

#[tokio::test]
async fn a_read_is_never_a_proposal() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    assert!(matches!(
        request(
            &mut socket,
            Some(&alpha),
            Command::Status(StatusRequest { target: None })
        )
        .await?,
        Outcome::Ok {
            reply: Reply::Teams { .. } | Reply::Overview { .. }
        }
    ));
    assert_eq!(
        request(
            &mut socket,
            Some(&alpha),
            Command::Room(RoomRequest::Read { since: None })
        )
        .await?,
        Outcome::Ok {
            reply: Reply::Room {
                entries: vec![],
                more: false
            }
        }
    );
    assert_eq!(f.state().proposals(), &[]);
    f.stop().await.map_err(io::Error::other)
}

#[tokio::test]
async fn an_answer_without_an_open_question_is_refused_without_a_proposal() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let owner = token(&f, "control.token")?;
    let mut socket = connect(&f.home.socket_file()).await?;
    assert!(matches!(
        request(&mut socket, Some(&owner), answer()?).await?,
        Outcome::Ok {
            reply: Reply::Applied { .. }
        }
    ));
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    assert!(matches!(
        request(&mut socket, Some(&alpha), answer()?).await?,
        Outcome::Error {
            error: agent_core::protocol::Failure {
                kind: FailureKind::Conflict,
                ..
            }
        }
    ));
    assert_eq!(f.state().proposals(), &[]);
    f.stop().await.map_err(io::Error::other)
}

/// The notice of a supervisor is immediate: it is filed for the human, not kept for the agreement of the others.
#[tokio::test]
async fn with_two_supervisors_a_notice_is_not_a_proposal() -> io::Result<()> {
    let supervisor_config = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"notify\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n";
    let mut f = setup_with(&solo_state(), supervisor_config).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    assert_eq!(
        request(
            &mut socket,
            Some(&alpha),
            Command::Notify(NotifyRequest {
                title: "alpha notice".to_owned(),
                text: "the build is green".to_owned()
            })
        )
        .await?,
        Outcome::Ok {
            reply: Reply::Notified {
                from: "supervisor alpha".to_owned()
            }
        }
    );
    assert_eq!(f.state().proposals(), &[]);
    f.stop().await.map_err(io::Error::other)?;
    let notifications = f.notifications();
    assert!(
        notifications
            .iter()
            .any(|text| text == "alpha notice\nFrom: supervisor alpha\n\nthe build is green\n"),
        "the notice of alpha is filed: {notifications:?}"
    );
    Ok(())
}
