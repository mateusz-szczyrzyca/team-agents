//! Answer preflight refusal and permission refusal regressions.

use super::*;
use agent_core::protocol::{
    AnswerInput, AnswerRequest, ControlRequest, Frame, Outcome, Request, RequestId, RoomRequest,
};
use agent_core::questions::Verdict;
use agent_core::state::{Question, RoomEntry};
use agent_runtime::history::Reader;
use std::{fs, io, num::NonZeroU32, os::unix::fs::PermissionsExt};

/// Creates a daemon with two independently authenticated supervisors and bounded retention.
async fn setup(state: &State, supervisors: bool, secret: &str) -> io::Result<Fixture> {
    let mut f = Fixture::new(state, 3, "done");
    let supervisor_config = if supervisors {
        "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n"
    } else {
        ""
    };
    fs::write(
        f.home.config_file(),
        format!(
            "{}\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nroom_keep = 20\n{supervisor_config}",
            config(3)
        ),
    )?;
    fs::write(f.home.secrets_file(), format!("github_token = \"{secret}\"\n"))?;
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

/// A valid changing command with a target absent from every fixture state.
fn stop(target: &str) -> io::Result<Command> {
    Ok(Command::Stop(ControlRequest {
        target: Target::Task(target.parse().map_err(io::Error::other)?),
    }))
}

#[tokio::test]
async fn an_unrecordable_answer_is_refused_before_it_changes_anything() -> io::Result<()> {
    for secret in ["M-1", "aemo", "**"] {
        let mut f = setup(&solo_state(), true, secret).await?;
        let before = f.state();
        let original_question = member_one(&before).open_question().cloned();
        assert_eq!(member_one(&before).status(), TaskStatus::Questions);
        assert!(original_question.is_some());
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
        let Outcome::Error { error } = outcome else {
            panic!("expected refusal");
        };
        assert_eq!(error.kind, FailureKind::Refused);
        let state = f.state();
        assert_eq!(member_one(&state).status(), TaskStatus::Questions);
        assert_eq!(member_one(&state).open_question(), original_question.as_ref());
        let content = fs::read_to_string(f.home.questions_file(&task(1), NonZeroU32::MIN))?;
        assert!(content.contains("**Verdict:**\n"));
        assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
        f.stop().await.map_err(io::Error::other)?;
        assert_eq!(history(&f)?, [] as [RoomEntry; 0]);
        let state = f.state();
        assert_eq!(member_one(&state).status(), TaskStatus::Questions);
        assert_eq!(member_one(&state).open_question(), original_question.as_ref());
    }
    Ok(())
}

#[tokio::test]
async fn a_permission_refusal_keeps_its_own_failure_when_it_cannot_be_recorded() -> io::Result<()> {
    let mut f = setup(&State::new(), true, "M-1").await?;
    let before = f.state();
    let beta = token(&f, "supervisors/beta/token")?;
    let mut connection = connect(&f.home.supervisor_socket_file()).await?;
    let outcome = request(&mut connection, Some(&beta), stop("task-20261229-120000-aaaa")?).await?;
    let Outcome::Error { error } = outcome else {
        panic!("expected refusal");
    };
    assert_eq!(error.kind, FailureKind::Refused);
    assert_eq!(
        error.message,
        "this supervisor may not send `stop`: it needs the `stop` permission"
    );
    assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
    assert_eq!(
        f.state().to_json().map_err(io::Error::other)?,
        before.to_json().map_err(io::Error::other)?
    );
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [RoomEntry; 0]);
    Ok(())
}
