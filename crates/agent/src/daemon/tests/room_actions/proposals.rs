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
            reply: Reply::Applied {
                tasks: vec![task(1)],
                entry: None,
            }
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

/// A control of a live task waits for the agreement of the other supervisors, and the task itself is untouched.
#[tokio::test]
async fn a_live_task_control_waits_for_agreement_and_leaves_its_target() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let command = Command::Stop(ControlRequest {
        target: Target::Task(task(1)),
    });
    let before = f.state();
    let outcome = request(&mut socket, Some(&alpha), command.clone()).await?;
    assert_eq!(
        serde_json::to_value(outcome).map_err(io::Error::other)?,
        serde_json::json!({ "status": "ok", "reply": { "kind": "proposed", "id": "P-1" } })
    );
    let proposals = f.state().proposals().to_vec();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].command, command);
    assert_eq!(
        member_one(&f.state()).status(),
        member_one(&before).status(),
        "the task was not touched while its stop waited"
    );
    assert_eq!(f.state().teams(), before.teams());
    f.stop().await.map_err(io::Error::other)
}

/// Every task control is retained for a live target and refused for a missing one.
#[tokio::test]
async fn task_controls_require_agreement_only_for_existing_targets() -> io::Result<()> {
    let supervisors = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"stop\", \"pause\", \"unpause\", \"resume\", \"renew\"]\n[supervisors.beta]\ncli = \"claude\"\n[accounts.example]\nowner = \"example\"\n";
    let mut f = setup_with(&solo_state(), supervisors).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let before = f.state();
    let controls: [fn(ControlRequest) -> Command; 5] = [
        Command::Stop,
        Command::Pause,
        Command::Unpause,
        Command::Resume,
        Command::Renew,
    ];
    for (index, control) in controls.into_iter().enumerate() {
        let command = control(ControlRequest {
            target: Target::Task(task(1)),
        });
        assert_eq!(
            request(&mut socket, Some(&alpha), command.clone()).await?,
            Outcome::Ok {
                reply: Reply::Proposed {
                    id: format!("P-{}", index + 1).parse().map_err(io::Error::other)?
                }
            }
        );
        assert_eq!(
            f.state().proposals().last().map(|proposal| &proposal.command),
            Some(&command)
        );
        assert_eq!(f.state().teams(), before.teams());
        let proposals = f.state().proposals().to_vec();
        let missing = control(ControlRequest {
            target: Target::Task(task(9)),
        });
        assert!(matches!(
            request(&mut socket, Some(&alpha), missing).await?,
            Outcome::Error {
                error: agent_core::protocol::Failure {
                    kind: FailureKind::NotFound,
                    ..
                }
            }
        ));
        assert_eq!(f.state().proposals(), proposals);
        assert_eq!(f.state().teams(), before.teams());
    }
    f.stop().await.map_err(io::Error::other)
}

/// Every other changing request with a missing target keeps its normal refusal and creates no proposal.
#[tokio::test]
async fn missing_change_targets_are_refused_without_proposals() -> io::Result<()> {
    use agent_core::protocol::{
        AcceptRequest, AddRequest, AgentList, RemoveRequest, RunRequest, SayRequest, SwapRequest,
    };
    use agent_core::state::{MergeMode, TaskListText};
    let supervisors = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"say\", \"swap\", \"remove\", \"accept\", \"add\", \"run\"]\n[supervisors.beta]\ncli = \"claude\"\n[accounts.example]\nowner = \"example\"\n";
    let mut f = setup_with(&solo_state(), supervisors).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let Command::Answer(mut missing_answer) = answer()? else {
        return Err(io::Error::other("answer fixture produced another command"));
    };
    missing_answer.task = task(9);
    let commands = vec![
        (Command::Answer(missing_answer), FailureKind::NotFound),
        (
            Command::Say(SayRequest {
                target: Target::Task(task(9)),
                text: "please look".to_owned().try_into().map_err(io::Error::other)?,
            }),
            FailureKind::NotFound,
        ),
        (
            Command::Swap(SwapRequest {
                task: task(9),
                agent: "claude-1".parse().map_err(io::Error::other)?,
            }),
            FailureKind::NotFound,
        ),
        (
            Command::Remove(RemoveRequest {
                team: crate::fixtures::team_id(9),
                force: false,
            }),
            FailureKind::NotFound,
        ),
        (
            Command::Accept(AcceptRequest {
                team: crate::fixtures::team_id(9),
            }),
            FailureKind::Refused,
        ),
        (
            Command::Add(AddRequest {
                round: "round-20261231-040009-c3d4".parse().map_err(io::Error::other)?,
                agent: "claude-1".parse().map_err(io::Error::other)?,
            }),
            FailureKind::NotFound,
        ),
        (
            Command::Run(RunRequest {
                allow_unpushed_base: false,
                repo: "missing".parse().map_err(io::Error::other)?,
                checkout: f
                    .home
                    .root()
                    .to_str()
                    .ok_or_else(|| io::Error::other("non-UTF8 fixture path"))?
                    .parse()
                    .map_err(io::Error::other)?,
                agents: AgentList::try_from(vec!["claude-1".parse().map_err(io::Error::other)?])
                    .map_err(io::Error::other)?,
                task_list: TaskListText::new("Fix the typo.\n".to_owned()).map_err(io::Error::other)?,
                coordinator: None,
                merge: MergeMode::Autopilot,
            }),
            FailureKind::Invalid,
        ),
    ];
    let before = f.state();
    for (command, kind) in commands {
        let name = command.name();
        let outcome = request(&mut socket, Some(&alpha), command).await?;
        assert!(
            matches!(&outcome, Outcome::Error { error } if error.kind == kind),
            "{name}: {outcome:?}"
        );
        assert_eq!(f.state().proposals(), before.proposals(), "{name}");
        assert_eq!(f.state().teams(), before.teams(), "{name}");
    }
    f.stop().await.map_err(io::Error::other)
}

/// A change asked for while a room turn is open is still a proposal like any other.
#[tokio::test]
async fn a_change_within_a_turn_is_a_proposal() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let outcome = request(
        &mut human,
        Some(&owner),
        Command::Room(RoomRequest::Say {
            supervisor: None,
            text: "please look at the question"
                .to_owned()
                .try_into()
                .map_err(io::Error::other)?,
            reply_to: None,
            request: None,
        }),
    )
    .await?;
    assert!(
        matches!(outcome, Outcome::Ok { .. }),
        "the human opened a turn: {outcome:?}"
    );
    assert!(f.state().room_turn().is_some(), "a room turn is open");
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let command = answer()?;
    let outcome = request(&mut socket, Some(&alpha), command.clone()).await?;
    assert_eq!(
        serde_json::to_value(outcome).map_err(io::Error::other)?,
        serde_json::json!({ "status": "ok", "reply": { "kind": "proposed", "id": "P-1" } })
    );
    assert_eq!(f.state().proposals().len(), 1);
    assert_eq!(f.state().proposals()[0].command, command);
    assert!(
        member_one(&f.state()).open_question().is_some(),
        "the target is untouched"
    );
    assert!(f.state().room_turn().is_some(), "the turn stays open");
    f.stop().await.map_err(io::Error::other)
}
