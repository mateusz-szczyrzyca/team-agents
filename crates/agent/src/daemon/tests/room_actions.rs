//! Authenticated supervisor changes must reach the room before their responses.

use super::*;
use agent_core::log::LogEvent;
use agent_core::protocol::{
    AnswerInput, AnswerRequest, ControlRequest, ControlToken, Frame, HistoryQuery, HistoryRequest, Outcome, Request,
    RequestId, RoomRequest,
};
use agent_core::questions::Verdict;
use agent_core::state::{Question, RoomAuthor, RoomEntry, RoomKind};
use agent_runtime::history::Reader;
use std::{fs, io, num::NonZeroU32, os::unix::fs::PermissionsExt};

/// Creates a daemon with given supervisors configuration.
async fn setup_with(state: &State, supervisor_config: &str) -> io::Result<Fixture> {
    let mut f = Fixture::new(state, 3, "done");
    fs::write(
        f.home.config_file(),
        format!(
            "{}\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nroom_keep = 20\n{supervisor_config}",
            config(3)
        ),
    )?;
    fs::write(f.home.secrets_file(), "github_token = \"20261229-120000-zzzz\"\n")?;
    fs::set_permissions(f.home.secrets_file(), fs::Permissions::from_mode(0o600))?;
    if !state.teams().is_empty() {
        let file = f.home.questions_file(&task(1), NonZeroU32::MIN);
        fs::create_dir_all(
            file.parent()
                .ok_or_else(|| io::Error::other("question path has no parent"))?,
        )?;
        fs::write(
            &file,
            "# Questions — fixture\n\n## 1. Which store?\na) memory\nb) disk\n\n**Recommended:** a) — simpler (fixture)\n\n**Verdict:**\n",
        )?;
        let mut saved = state.clone();
        let (_, mut member) = saved
            .find_task_mut(&task(1))
            .ok_or_else(|| io::Error::other("task missing"))?;
        member.transition(TaskStatus::Running).map_err(io::Error::other)?;
        member.transition(TaskStatus::Questions).map_err(io::Error::other)?;
        member
            .ask_question(Question::new(NonZeroU32::MIN, abs(&file), at(0)))
            .map_err(io::Error::other)?;
        fs::write(f.home.state_file(), saved.to_json().map_err(io::Error::other)?)?;
    }
    let setup = f.setup();
    f.daemon = Some(tokio::spawn(run(setup, f.shutdown.clone())));
    tokio::time::timeout(PATIENCE, async {
        while !f.home.socket_file().exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(io::Error::other)?;
    let token = token(&f, "control.token")?;
    let mut owner = connect(&f.home.socket_file()).await?;
    let outcome = request(
        &mut owner,
        Some(&token),
        Command::Status(StatusRequest { target: None }),
    )
    .await?;
    assert!(matches!(outcome, Outcome::Ok { .. }));
    Ok(f)
}

/// Wrapper selecting original two-supervisor or empty configuration.
async fn setup(state: &State, supervisors: bool) -> io::Result<Fixture> {
    let supervisor_config = if supervisors {
        "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n"
    } else {
        ""
    };
    setup_with(state, supervisor_config).await
}

/// Single-supervisor setup.
async fn setup_single(state: &State) -> io::Result<Fixture> {
    let supervisor_config = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[accounts.example]\nowner = \"example\"\n";
    setup_with(state, supervisor_config).await
}

/// Reads an issued credential without using the current agent's environment.
fn token(f: &Fixture, relative: &str) -> io::Result<String> {
    Ok(fs::read_to_string(f.home.root().join(relative))?.trim().to_owned())
}

/// Opens either listener in a temporary daemon home.
async fn connect(path: &Path) -> io::Result<RawConnection> {
    let stream = tokio::time::timeout(PATIENCE, tokio::net::UnixStream::connect(path))
        .await
        .map_err(io::Error::other)??;
    let (reader, writer) = stream.into_split();
    Ok(RawConnection {
        reader: tokio::io::BufReader::new(reader),
        writer,
    })
}

/// Sends a command and consumes exactly its response.
async fn request(connection: &mut RawConnection, token: Option<&str>, command: Command) -> io::Result<Outcome> {
    let mut request = Request::new(RequestId(1), Client::Cli, command);
    request.token = token.map(|value| ControlToken::new(value.to_owned()));
    let line = request.to_line().map_err(io::Error::other)?;
    crate::lines::write_line(&mut connection.writer, &line)
        .await
        .map_err(io::Error::other)?;
    let line = tokio::time::timeout(PATIENCE, crate::lines::read_line(&mut connection.reader, 1 << 24))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "response missing"))?;
    let Frame::Response(response) = Frame::from_line(&line).map_err(io::Error::other)? else {
        return Err(io::Error::other("unexpected event"));
    };
    assert_eq!(response.id, RequestId(1));
    Ok(response.result)
}

/// Reads the room after an operation has answered, establishing the response ordering contract.
async fn room(f: &Fixture) -> io::Result<Vec<RoomEntry>> {
    let mut owner = connect(&f.home.socket_file()).await?;
    let owner_token = token(f, "control.token")?;
    let Outcome::Ok {
        reply: Reply::Room { entries, more: false },
    } = request(
        &mut owner,
        Some(&owner_token),
        Command::Room(RoomRequest::Read { since: None }),
    )
    .await?
    else {
        return Err(io::Error::other("room read failed"));
    };
    Ok(entries)
}

/// A valid changing command with a target absent from every fixture state.
fn stop(target: &str) -> io::Result<Command> {
    Ok(Command::Stop(ControlRequest {
        target: Target::Task(target.parse().map_err(io::Error::other)?),
    }))
}

/// Reads all retained room history, independent of the shorter state tail.
fn history(f: &Fixture) -> io::Result<Vec<RoomEntry>> {
    Reader::open(&f.home.history_file())
        .map_err(io::Error::other)?
        .daemon_logs()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|row| row.event() == LogEvent::RoomPosted)
        .map(|row| serde_json::from_value(row.fields()["entry"].clone()).map_err(io::Error::other))
        .collect()
}

/// Checks the trusted author and the operation's identifying fields.
fn check_action(entry: &RoomEntry, name: &str, command: &str, target: &str) {
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert_eq!(entry.kind, RoomKind::Action);
    for value in [name, command, target] {
        assert!(
            entry.text.as_str().contains(value),
            "missing {value} in {:?}",
            entry.text
        );
    }
}

#[tokio::test]
async fn an_answer_by_a_supervisor_is_an_action_entry() -> io::Result<()> {
    let mut f = setup_single(&solo_state()).await?;
    assert_eq!(member_one(&f.state()).status(), TaskStatus::Questions);
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let command = Command::Answer(AnswerRequest {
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
    });
    let outcome = request(&mut connection, Some(&alpha), command).await?;
    assert!(
        matches!(
            outcome,
            Outcome::Ok {
                reply: Reply::Applied { .. }
            }
        ),
        "{outcome:?}"
    );
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1);
    check_action(&entries[0], "alpha", "answer", task(1).as_str());
    assert!(member_one(&f.state()).open_question().is_none());
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_refused_request_is_written_with_its_refusal() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    for (index, name, kind) in [(0, "alpha", FailureKind::NotFound), (1, "beta", FailureKind::Refused)] {
        let credential = token(&f, &format!("supervisors/{name}/token"))?;
        let Outcome::Error { error } =
            request(&mut connection, Some(&credential), stop("task-20261229-120000-aaaa")?).await?
        else {
            panic!("missing refusal");
        };
        assert_eq!(error.kind, kind);
        let entries = room(&f).await?;
        assert_eq!(entries.len(), index + 1);
        check_action(&entries[index], name, "stop", "task-20261229-120000-aaaa");
        assert!(entries[index].text.as_str().contains(&error.message));
    }
    let entries = room(&f).await?;
    assert_ne!(entries[0].id, entries[1].id);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_status_request_writes_no_entry() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    assert!(matches!(
        request(
            &mut connection,
            Some(&alpha),
            Command::Status(StatusRequest { target: None })
        )
        .await?,
        Outcome::Ok { .. }
    ));
    assert_eq!(room(&f).await?, [] as [agent_core::state::RoomEntry; 0]);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [agent_core::state::RoomEntry; 0]);
    Ok(())
}

#[tokio::test]
async fn an_invalid_supervisor_token_is_not_attributed() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    for credential in [Some("invented-invalid-token"), None] {
        let Outcome::Error { error } = request(&mut connection, credential, stop("task-20261229-120000-aaaa")?).await?
        else {
            panic!("missing authentication refusal");
        };
        assert_eq!(error.kind, FailureKind::Refused);
        assert_eq!(room(&f).await?, [] as [agent_core::state::RoomEntry; 0]);
    }
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [agent_core::state::RoomEntry; 0]);
    Ok(())
}

#[tokio::test]
async fn actions_preserve_an_open_turn_and_apply_room_retention() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut owner = connect(&f.home.socket_file()).await?;
    let owner_token = token(&f, "control.token")?;
    assert!(matches!(
        request(
            &mut owner,
            Some(&owner_token),
            Command::Room(RoomRequest::Say {
                supervisor: None,
                text: "please inspect".to_owned().try_into().map_err(io::Error::other)?,
                reply_to: None,
                request: None,
            })
        )
        .await?,
        Outcome::Ok { .. }
    ));
    let before = f.state().room_turn().cloned();
    assert!(before.is_some());
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    for _ in 0..22 {
        let Outcome::Error { error } =
            request(&mut connection, Some(&alpha), stop("task-20261229-120000-aaaa")?).await?
        else {
            panic!("missing operation refusal");
        };
        assert_eq!(error.kind, FailureKind::NotFound);
    }
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 20);
    for entry in &entries {
        check_action(entry, "alpha", "stop", "task-20261229-120000-aaaa");
    }
    assert_eq!(f.state().room_turn(), before.as_ref());
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(f.state().room(), entries);
    let rows = history(&f)?;
    assert_eq!(rows.len(), 23);
    assert_eq!(&rows[3..], entries);
    Ok(())
}

#[tokio::test]
async fn action_refusals_mask_known_secrets() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let Outcome::Error { error } = request(&mut connection, Some(&alpha), stop("task-20261229-120000-zzzz")?).await?
    else {
        panic!("missing refusal");
    };
    assert_eq!(error.kind, FailureKind::NotFound);
    assert!(error.message.contains("20261229-120000-zzzz"));
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1);
    check_action(&entries[0], "alpha", "stop", "task-***");
    assert!(!entries[0].text.as_str().contains("20261229-120000-zzzz"));
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    assert!(!fs::read_to_string(f.home.state_file())?.contains("20261229-120000-zzzz"));
    Ok(())
}

#[tokio::test]
async fn owner_changes_without_supervisors_write_no_room_entry() -> io::Result<()> {
    let mut f = setup(&State::new(), false).await?;
    let mut owner = connect(&f.home.socket_file()).await?;
    let owner_token = token(&f, "control.token")?;
    let Outcome::Error { error } = request(&mut owner, Some(&owner_token), stop("task-20261229-120000-aaaa")?).await?
    else {
        panic!("missing refusal");
    };
    assert_eq!(error.kind, FailureKind::NotFound);
    assert_eq!(f.state().room(), []);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [agent_core::state::RoomEntry; 0]);
    Ok(())
}

#[tokio::test]
async fn every_excluded_command_writes_no_action_entry() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let commands = [
        Command::Status(StatusRequest { target: None }),
        Command::Show(ShowRequest {
            target: Target::Task(task(1)),
        }),
        Command::Subscribe(SubscribeRequest { team: None }),
        Command::History(HistoryRequest {
            query: HistoryQuery::newest(1),
        }),
        Command::RestartCheck,
        Command::Room(RoomRequest::Read { since: None }),
    ];
    for command in commands {
        let name = command.name();
        let mut connection = connect(&f.home.supervisor_socket_file()).await?;
        let outcome = request(&mut connection, Some(&alpha), command).await?;
        match name {
            "show" => assert!(matches!(
                outcome,
                Outcome::Error {
                    error: agent_core::protocol::Failure {
                        kind: FailureKind::NotFound,
                        ..
                    }
                }
            )),
            "restart_check" => assert!(matches!(
                outcome,
                Outcome::Error {
                    error: agent_core::protocol::Failure {
                        kind: FailureKind::Refused,
                        ..
                    }
                }
            )),
            _ => assert!(matches!(outcome, Outcome::Ok { .. }), "{name}: {outcome:?}"),
        }
        assert!(room(&f).await?.is_empty(), "{name} wrote an action");
    }
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [agent_core::state::RoomEntry; 0]);
    Ok(())
}

#[tokio::test]
async fn an_asynchronous_run_refusal_is_recorded_before_the_response() -> io::Result<()> {
    use agent_core::protocol::RunRequest;
    use agent_core::state::{MergeMode, TaskListText};

    let mut f = Fixture::new(&State::new(), 3, "done");
    fs::write(
        f.home.config_file(),
        format!(
            "{}\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"run\"]\n[accounts.example]\nowner = \"example\"\n",
            config(3)
        ),
    )?;
    f.start().await;
    tokio::time::timeout(PATIENCE, async {
        while !f.home.supervisor_socket_file().exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(io::Error::other)?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let missing = f.home.root().join("missing-checkout");
    let command = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: abs(&missing),
        agents: vec!["claude-1".parse().map_err(io::Error::other)?]
            .try_into()
            .map_err(io::Error::other)?,
        task_list: TaskListText::new(crate::fixtures::LIST.to_owned()).map_err(io::Error::other)?,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });
    let outcome = request(&mut connection, Some(&alpha), command).await?;
    let Outcome::Error { error } = outcome else {
        panic!("a missing checkout must be refused: {outcome:?}");
    };
    assert_eq!(error.kind, FailureKind::Refused);
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1);
    check_action(&entries[0], "alpha", "run", repo().as_str());
    assert!(entries[0].text.as_str().contains(&error.message));
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

mod notice_preflight;
mod proposals;

mod voting;

/// One supervisor post with an optional request id.
async fn supervisor_post(
    connection: &mut RawConnection,
    credential: &str,
    id: Option<&str>,
    text: &str,
) -> io::Result<Outcome> {
    use std::str::FromStr;

    use agent_core::ids::RoomRequestId;
    let request = RoomRequest::Post {
        text: text.to_owned().try_into().map_err(io::Error::other)?,
        reply_to: None,
        request: id.map(RoomRequestId::from_str).transpose().map_err(io::Error::other)?,
    };
    self::request(connection, Some(credential), Command::Room(request)).await
}

/// One human dashboard say with an optional request id.
async fn dashboard_say(
    connection: &mut RawConnection,
    token: &str,
    login: &str,
    id: Option<&str>,
    text: &str,
) -> io::Result<Outcome> {
    use std::str::FromStr;

    use agent_core::ids::RoomRequestId;
    let action = RoomRequest::Say {
        supervisor: None,
        text: text.to_owned().try_into().map_err(io::Error::other)?,
        reply_to: None,
        request: id.map(RoomRequestId::from_str).transpose().map_err(io::Error::other)?,
    };
    let mut request = Request::new(
        RequestId(1),
        Client::Dashboard {
            login: login.parse().map_err(io::Error::other)?,
        },
        Command::Room(action),
    );
    request.token = Some(ControlToken::new(token.to_owned()));
    let line = request.to_line().map_err(io::Error::other)?;
    crate::lines::write_line(&mut connection.writer, &line)
        .await
        .map_err(io::Error::other)?;
    let line = tokio::time::timeout(PATIENCE, crate::lines::read_line(&mut connection.reader, 1 << 24))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "response missing"))?;
    let Frame::Response(response) = Frame::from_line(&line).map_err(io::Error::other)? else {
        return Err(io::Error::other("unexpected event"));
    };
    assert_eq!(response.id, RequestId(1));
    Ok(response.result)
}

/// The entry id an applied room post answered with.
fn applied_entry(outcome: &Outcome) -> io::Result<agent_core::state::RoomId> {
    let Outcome::Ok {
        reply: Reply::Applied { entry: Some(entry), .. },
    } = outcome
    else {
        return Err(io::Error::other(format!(
            "expected an applied post with an entry id: {outcome:?}"
        )));
    };
    Ok(entry.clone())
}

/// One carrying supervisor post with an optional request id.
async fn supervisor_carried_post(
    connection: &mut RawConnection,
    credential: &str,
    id: Option<&str>,
    text: &str,
) -> io::Result<Outcome> {
    use std::str::FromStr;

    use agent_core::ids::RoomRequestId;
    let request = RoomRequest::CarriedPost {
        text: text.to_owned().try_into().map_err(io::Error::other)?,
        reply_to: None,
        turn: ControlToken::new("invented-turn".to_owned()),
        request: id.map(RoomRequestId::from_str).transpose().map_err(io::Error::other)?,
    };
    self::request(connection, Some(credential), Command::Room(request)).await
}

#[tokio::test]
async fn a_second_post_with_the_same_request_id_writes_no_entry() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let first = supervisor_post(&mut connection, &alpha, Some("review-ready"), "ready for review").await?;
    let first_entry = {
        let Outcome::Ok {
            reply: Reply::Applied { entry, .. },
        } = &first
        else {
            panic!("the first post is applied: {first:?}");
        };
        entry.clone()
    };
    let second = supervisor_post(&mut connection, &alpha, Some("review-ready"), "ready for review").await?;
    assert_eq!(first, second, "a repeat answers with the entry of its first send");
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1, "a repeated post writes nothing");
    let Some(id) = first_entry else {
        panic!("an applied post answers with its entry id");
    };
    assert_eq!(entries[0].id, id);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_second_carried_post_with_the_same_request_id_writes_no_entry() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let first = supervisor_carried_post(&mut connection, &alpha, Some("carried-ready"), "ready for review").await?;
    let first_entry = {
        let Outcome::Ok {
            reply: Reply::Applied { entry, .. },
        } = &first
        else {
            panic!("the first carried post is applied: {first:?}");
        };
        entry.clone()
    };
    let second = supervisor_carried_post(&mut connection, &alpha, Some("carried-ready"), "ready for review").await?;
    assert_eq!(first, second, "a repeat answers with the entry of its first send");
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1, "a repeated carried post writes nothing");
    let Some(id) = first_entry else {
        panic!("an applied carried post answers with its entry id");
    };
    assert_eq!(entries[0].id, id);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn the_same_request_id_of_two_authors_writes_two_entries() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    supervisor_post(&mut connection, &alpha, Some("review-ready"), "ready for review").await?;
    let mut beta = connect(&f.home.supervisor_socket_file()).await?;
    let beta_token = token(&f, "supervisors/beta/token")?;
    supervisor_post(&mut beta, &beta_token, Some("review-ready"), "mine too").await?;
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 2);
    assert_ne!(entries[0].id, entries[1].id);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_post_without_a_request_id_is_written_each_time() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    supervisor_post(&mut connection, &alpha, None, "ready for review").await?;
    supervisor_post(&mut connection, &alpha, None, "ready for review").await?;
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 2);
    assert_ne!(entries[0].id, entries[1].id);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_second_human_say_with_the_same_request_id_writes_no_entry() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.socket_file()).await?;
    let owner = token(&f, "control.token")?;
    let login = "owner@example.com";
    let first = dashboard_say(
        &mut connection,
        &owner,
        login,
        Some("dashboard-retry"),
        "please inspect",
    )
    .await?;
    let id = applied_entry(&first)?;
    let second = dashboard_say(
        &mut connection,
        &owner,
        login,
        Some("dashboard-retry"),
        "please inspect",
    )
    .await?;
    assert_eq!(first, second, "a repeat answers with the entry of its first send");
    assert_eq!(applied_entry(&second)?, id);
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1, "a repeated human say writes nothing");
    assert_eq!(entries[0].id, id);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn the_last_sixty_four_request_ids_of_an_author_are_remembered() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.socket_file()).await?;
    let owner = token(&f, "control.token")?;
    let login = "owner@example.com";
    let mut ids = Vec::new();
    for index in 0..64 {
        let outcome = dashboard_say(
            &mut connection,
            &owner,
            login,
            Some(&format!("keep-{index}")),
            &format!("post {index}"),
        )
        .await?;
        ids.push(applied_entry(&outcome)?);
    }
    assert_eq!(history(&f)?.len(), 64, "sixty-four distinct posts are written");
    for index in [0usize, 63] {
        let outcome = dashboard_say(&mut connection, &owner, login, Some(&format!("keep-{index}")), "repeat").await?;
        assert_eq!(
            applied_entry(&outcome)?,
            ids[index],
            "the retained id {index} answers its first entry"
        );
    }
    assert_eq!(
        history(&f)?.len(),
        64,
        "retries of the newest sixty-four ids write nothing"
    );
    let extra = dashboard_say(&mut connection, &owner, login, Some("keep-64"), "post 64").await?;
    let extra_id = applied_entry(&extra)?;
    assert_eq!(history(&f)?.len(), 65, "a sixty-fifth distinct post is written");
    let retained = dashboard_say(&mut connection, &owner, login, Some("keep-1"), "repeat").await?;
    assert_eq!(
        applied_entry(&retained)?,
        ids[1],
        "the second oldest id is still retained"
    );
    assert_eq!(history(&f)?.len(), 65, "the newest sixty-four ids write nothing");
    let evicted = dashboard_say(&mut connection, &owner, login, Some("keep-0"), "post 0 again").await?;
    let evicted_id = applied_entry(&evicted)?;
    assert_ne!(evicted_id, ids[0], "the oldest id was forgotten and writes a new entry");
    assert_eq!(history(&f)?.len(), 66, "the forgotten id writes a second entry");
    let newest = dashboard_say(&mut connection, &owner, login, Some("keep-64"), "repeat").await?;
    assert_eq!(applied_entry(&newest)?, extra_id, "the newest id is still retained");
    assert_eq!(history(&f)?.len(), 66, "the newest id writes nothing");
    f.stop().await.map_err(io::Error::other)?;
    Ok(())
}

#[tokio::test]
async fn the_request_id_bound_is_per_author() -> io::Result<()> {
    let mut f = setup(&State::new(), true).await?;
    let mut connection = connect(&f.home.socket_file()).await?;
    let owner = token(&f, "control.token")?;
    let alice = "alice@example.com";
    let bob = "bob@example.com";
    let mut alice_ids = Vec::new();
    for index in 0..64 {
        let outcome = dashboard_say(
            &mut connection,
            &owner,
            alice,
            Some(&format!("shared-{index}")),
            &format!("alice {index}"),
        )
        .await?;
        alice_ids.push(applied_entry(&outcome)?);
    }
    let bob_first = dashboard_say(&mut connection, &owner, bob, Some("shared-0"), "bob 0").await?;
    let bob_id = applied_entry(&bob_first)?;
    assert_ne!(bob_id, alice_ids[0], "another author's id writes its own entry");
    assert_eq!(history(&f)?.len(), 65);
    let alice_retry = dashboard_say(&mut connection, &owner, alice, Some("shared-0"), "alice 0").await?;
    assert_eq!(
        applied_entry(&alice_retry)?,
        alice_ids[0],
        "alice's oldest id is still retained"
    );
    assert_eq!(history(&f)?.len(), 65);
    dashboard_say(&mut connection, &owner, alice, Some("shared-64"), "alice 64").await?;
    assert_eq!(history(&f)?.len(), 66);
    let alice_evicted = dashboard_say(&mut connection, &owner, alice, Some("shared-0"), "alice 0 again").await?;
    let alice_new = applied_entry(&alice_evicted)?;
    assert_ne!(
        alice_new, alice_ids[0],
        "alice's oldest id was evicted by her sixty-fifth post"
    );
    assert_eq!(history(&f)?.len(), 67);
    let bob_retry = dashboard_say(&mut connection, &owner, bob, Some("shared-0"), "bob 0").await?;
    assert_eq!(
        applied_entry(&bob_retry)?,
        bob_id,
        "bob's id is unaffected by alice's eviction"
    );
    assert_eq!(history(&f)?.len(), 67);
    f.stop().await.map_err(io::Error::other)?;
    Ok(())
}
