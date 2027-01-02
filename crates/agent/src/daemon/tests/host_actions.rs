//! Owner-only host-action audit: what a supervisor's host tool did must reach the room as a retained,
//! daemon-authored action entry — accepted or refused — without changing a turn and without starting a model run.
//!
//! The `host_action` variant is not in the protocol enum yet, so every request here is written as raw JSON inside a
//! request serde builds itself: the file compiles against the current build, and only a daemon that serves
//! `host_action` can make these tests pass.

use super::*;
use agent_core::log::LogEvent;
use agent_core::protocol::{ControlToken, Frame, Outcome, Request, RequestId, RoomRequest};
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind};
use agent_runtime::control_tokens::write_run_token;
use agent_runtime::history::Reader;
use serde_json::{Value, json};
use std::{fs, io, os::unix::fs::PermissionsExt};

/// The secret configured in the home: what a host-action detail must never carry into the room, the state or the
/// history unmasked.
const SECRET: &str = "20261229-120000-zzzz";

/// An invented run credential written to its token file; no live run of this daemon backs it.
const RUN_CREDENTIAL: &str = "run-credential-without-a-live-run-000000000000000000000000000000";

/// The host-action verbs with the outcome each audit test reports: `restart` is the one the plan sends waiting.
const VERBS: [(&str, &str); 3] = [("status", "done"), ("notify", "refused"), ("rebuild", "failed")];

/// Starts a daemon in a full sandbox with supervisors alpha and beta, no model runs, and both listeners up.
///
/// `require_token` is the value of `[control] require_token`.
async fn setup(require_token: bool) -> io::Result<Fixture> {
    let mut f = Fixture::new(&State::new(), 3, "done");
    fs::write(
        f.home.config_file(),
        format!(
            "{}\n[control]\nrequire_token = {}\n[sandbox]\nmode = \"full\"\n[supervision]\nroom_keep = 20\n\
             [supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n",
            config(3),
            if require_token { "true" } else { "false" }
        ),
    )?;
    fs::write(f.home.secrets_file(), format!("github_token = \"{SECRET}\"\n"))?;
    fs::set_permissions(f.home.secrets_file(), fs::Permissions::from_mode(0o600))?;
    let daemon = f.setup();
    f.daemon = Some(tokio::spawn(run(daemon, f.shutdown.clone())));
    listener_up(&f.home.socket_file()).await?;
    listener_up(&f.home.supervisor_socket_file()).await?;
    let owner = token(&f, "control.token")?;
    let mut probe = connect(&f.home.socket_file()).await?;
    let mut request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Status(StatusRequest { target: None }),
    );
    request.token = Some(ControlToken::new(owner));
    assert!(matches!(
        send(&mut probe, &request.to_line().map_err(io::Error::other)?).await?,
        Outcome::Ok { .. }
    ));
    Ok(f)
}

/// Waits until one listener's socket file exists; the daemon creates each file when it starts to serve.
async fn listener_up(path: &Path) -> io::Result<()> {
    tokio::time::timeout(PATIENCE, async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(io::Error::other)
}

/// Reads an issued credential only after the listener that wrote it is up.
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

/// The wire JSON of one host-action audit report, exactly as the plan fixes the schema.
fn host_action(supervisor: &str, verb: &str, mode: Option<&str>, outcome: &str, detail: Option<&str>) -> Value {
    json!({
        "command": "room",
        "action": "host_action",
        "supervisor": supervisor,
        "verb": verb,
        "mode": mode,
        "outcome": outcome,
        "detail": detail,
    })
}

/// One request line carrying `body` as its command: the protocol fields come from serde, the unimplemented
/// `host_action` variant only from the raw JSON, so the daemon alone decides it.
fn audit_line(client: Client, token: Option<&str>, body: Value) -> io::Result<String> {
    let mut request = Request::new(RequestId(1), client, Command::Room(RoomRequest::Read { since: None }));
    request.token = token.map(|value| ControlToken::new(value.to_owned()));
    let mut value = serde_json::to_value(&request).map_err(io::Error::other)?;
    value
        .as_object_mut()
        .ok_or_else(|| io::Error::other("a request is an object"))?
        .insert("request".to_owned(), body);
    let mut line = serde_json::to_string(&value).map_err(io::Error::other)?;
    line.push('\n');
    Ok(line)
}

/// Sends one request line as it is and consumes exactly its response. The response id is not checked: while the
/// variant is missing, the answer is the socket layer's refusal of its own making.
async fn send(connection: &mut RawConnection, line: &str) -> io::Result<Outcome> {
    crate::lines::write_line(&mut connection.writer, line)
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
    Ok(response.result)
}

/// Reads the room after an operation has answered.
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

/// Sends a plain command with a token and consumes exactly its response.
async fn request(connection: &mut RawConnection, token: Option<&str>, command: Command) -> io::Result<Outcome> {
    let mut request = Request::new(RequestId(1), Client::Cli, command);
    request.token = token.map(|value| ControlToken::new(value.to_owned()));
    send(connection, &request.to_line().map_err(io::Error::other)?).await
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

/// Asserts the typed refusal an unaccepted `host_action` request must get; the reason in words belongs to the
/// daemon and is not part of this contract.
fn assert_refused(outcome: Outcome) {
    let Outcome::Error { error } = outcome else {
        panic!("host_action was not refused: {outcome:?}");
    };
    assert_eq!(error.kind, FailureKind::Refused);
}

/// Checks the trusted author and the identifying fields of one host-action audit entry.
fn check_host_action(entry: &RoomEntry, supervisor: &str, verb: &str, outcome: &str) {
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert_eq!(entry.kind, RoomKind::Action);
    for value in [supervisor, &format!("hostctl {verb}"), "daemon", outcome] {
        assert!(
            entry.text.as_str().contains(value),
            "missing {value} in {:?}",
            entry.text
        );
    }
}

#[tokio::test]
async fn a_hostctl_restart_is_an_action_entry() -> io::Result<()> {
    let mut f = setup(true).await?;
    let owner = token(&f, "control.token")?;
    let mut connection = connect(&f.home.socket_file()).await?;
    let line = audit_line(
        Client::Cli,
        Some(&owner),
        host_action("alpha", "restart", Some("wait"), "done", None),
    )?;
    let outcome = send(&mut connection, &line).await?;
    assert!(matches!(outcome, Outcome::Ok { .. }), "{outcome:?}");
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1);
    check_host_action(&entries[0], "alpha", "restart", "done");
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn the_other_hostctl_verbs_are_action_entries() -> io::Result<()> {
    let mut f = setup(true).await?;
    let owner = token(&f, "control.token")?;
    let mut connection = connect(&f.home.socket_file()).await?;
    for (verb, outcome_name) in VERBS {
        let line = audit_line(
            Client::Cli,
            Some(&owner),
            host_action("alpha", verb, None, outcome_name, None),
        )?;
        let outcome = send(&mut connection, &line).await?;
        assert!(matches!(outcome, Outcome::Ok { .. }), "hostctl {verb}: {outcome:?}");
    }
    let entries = room(&f).await?;
    assert_eq!(entries.len(), VERBS.len());
    for (entry, (verb, outcome_name)) in entries.iter().zip(VERBS) {
        check_host_action(entry, "alpha", verb, outcome_name);
    }
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_hostctl_refusal_detail_is_masked_in_state_and_history() -> io::Result<()> {
    let mut f = setup(true).await?;
    let owner = token(&f, "control.token")?;
    let mut connection = connect(&f.home.socket_file()).await?;
    let line = audit_line(
        Client::Cli,
        Some(&owner),
        host_action("alpha", "notify", None, "refused", Some(SECRET)),
    )?;
    assert!(matches!(send(&mut connection, &line).await?, Outcome::Ok { .. }));
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1);
    check_host_action(&entries[0], "alpha", "notify", "refused");
    assert!(!entries[0].text.as_str().contains(SECRET));
    f.stop().await.map_err(io::Error::other)?;
    let rows = history(&f)?;
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].text.as_str().contains(SECRET));
    assert!(!fs::read_to_string(f.home.state_file())?.contains(SECRET));
    Ok(())
}

#[tokio::test]
async fn a_hostctl_keeps_the_open_turn_unchanged() -> io::Result<()> {
    let mut f = setup(true).await?;
    let owner = token(&f, "control.token")?;
    let mut connection = connect(&f.home.socket_file()).await?;
    request(
        &mut connection,
        Some(&owner),
        Command::Room(RoomRequest::Say {
            supervisor: None,
            text: "please inspect".to_owned().try_into().map_err(io::Error::other)?,
            reply_to: None,
            request: None,
        }),
    )
    .await?;
    let before = f.state().room_turn().cloned();
    assert!(before.is_some());
    let line = audit_line(
        Client::Cli,
        Some(&owner),
        host_action("alpha", "restart", Some("wait"), "done", None),
    )?;
    assert!(matches!(send(&mut connection, &line).await?, Outcome::Ok { .. }));
    assert_eq!(f.state().room_turn(), before.as_ref());
    let entries = room(&f).await?;
    let actions: Vec<&RoomEntry> = entries.iter().filter(|entry| entry.kind == RoomKind::Action).collect();
    assert_eq!(actions.len(), 1);
    check_host_action(actions[0], "alpha", "restart", "done");
    assert_eq!(f.notifications(), [] as [String; 0]);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_hostctl_without_the_owner_token_is_refused_although_tokens_are_optional() -> io::Result<()> {
    use agent_core::decide::control::{Authority, Listener, Refusal, TokenRequirement, authorize};

    let mut f = setup(true).await?;
    let owner = token(&f, "control.token")?;
    let owner_credential = ControlToken::new(owner.clone());
    let body = host_action("alpha", "restart", Some("wait"), "done", None);
    let mut connection = connect(&f.home.socket_file()).await?;
    for credential in [None, Some("invented-invalid-token")] {
        let line = audit_line(Client::Cli, credential, body.clone())?;
        let parsed = Request::from_line(&line).map_err(io::Error::other)?;
        assert_eq!(
            authorize(
                &parsed,
                Listener::Control,
                TokenRequirement::Optional,
                &owner_credential,
                &[],
                &[]
            ),
            Err(Refusal::InvalidOwnerToken)
        );
        let outcome = send(&mut connection, &audit_line(Client::Cli, credential, body.clone())?).await?;
        assert_refused(outcome);
        assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
    }
    let line = audit_line(Client::Cli, Some(&owner), body.clone())?;
    let parsed = Request::from_line(&line).map_err(io::Error::other)?;
    assert_eq!(
        authorize(
            &parsed,
            Listener::Control,
            TokenRequirement::Optional,
            &owner_credential,
            &[],
            &[]
        ),
        Ok(Authority::Owner)
    );
    assert!(matches!(
        send(&mut connection, &audit_line(Client::Cli, Some(&owner), body)?).await?,
        Outcome::Ok { .. }
    ));
    let entries = room(&f).await?;
    assert_eq!(entries.len(), 1);
    check_host_action(&entries[0], "alpha", "restart", "done");
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, entries);
    Ok(())
}

#[tokio::test]
async fn a_hostctl_with_a_supervisor_token_is_refused_on_both_sockets() -> io::Result<()> {
    let mut f = setup(true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let body = host_action("alpha", "restart", Some("wait"), "done", None);
    let mut supervisor = connect(&f.home.supervisor_socket_file()).await?;
    let outcome = send(&mut supervisor, &audit_line(Client::Cli, Some(&alpha), body.clone())?).await?;
    assert_refused(outcome);
    assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
    let mut owner = connect(&f.home.socket_file()).await?;
    let outcome = send(&mut owner, &audit_line(Client::Cli, Some(&alpha), body)?).await?;
    assert_refused(outcome);
    assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [RoomEntry; 0]);
    Ok(())
}

#[tokio::test]
async fn a_hostctl_with_a_run_credential_is_refused() -> io::Result<()> {
    let mut f = setup(true).await?;
    write_run_token(f.home.root(), &run_id(1), &ControlToken::new(RUN_CREDENTIAL.to_owned()))
        .map_err(io::Error::other)?;
    let body = host_action("alpha", "restart", Some("wait"), "done", None);
    let mut connection = connect(&f.home.socket_file()).await?;
    // The written file is no live credential of this daemon: a run may not file a host audit for anyone.
    let outcome = send(
        &mut connection,
        &audit_line(Client::Run { task: task(1) }, Some(RUN_CREDENTIAL), body)?,
    )
    .await?;
    assert_refused(outcome);
    assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [RoomEntry; 0]);
    Ok(())
}

#[tokio::test]
async fn a_hostctl_for_an_unknown_supervisor_is_refused() -> io::Result<()> {
    let mut f = setup(true).await?;
    let owner = token(&f, "control.token")?;
    let body = host_action("gamma", "restart", Some("wait"), "done", None);
    let mut connection = connect(&f.home.socket_file()).await?;
    let outcome = send(&mut connection, &audit_line(Client::Cli, Some(&owner), body)?).await?;
    assert_refused(outcome);
    assert_eq!(room(&f).await?, [] as [RoomEntry; 0]);
    f.stop().await.map_err(io::Error::other)?;
    assert_eq!(history(&f)?, [] as [RoomEntry; 0]);
    Ok(())
}
