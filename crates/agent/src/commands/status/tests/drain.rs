//! `agent status` says while the daemon drains for a waiting restart, in text and in `--json`.

use agent_core::protocol::{Frame, Reply, Request, Response, TeamSummary};
use agent_core::state::Timestamp;
use agent_runtime::clock::SharedClock;
use time::UtcOffset;

use super::*;
use crate::client::Connection;
use crate::fixtures::{at, team_state};
use crate::testing::ManualClock;

/// One team as the daemon lists it.
fn listed_team() -> Vec<TeamSummary> {
    vec![TeamSummary::from(&team_state().teams()[0])]
}

/// A fake daemon that answers every request in the format the request asks for, with one team and `drain_until`.
async fn serve_draining(listener: tokio::net::UnixListener, teams: Vec<TeamSummary>, drain_until: Option<Timestamp>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let teams = teams.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() != 0 {
                let (request, format) = Request::from_line_negotiated(&line).unwrap();
                let mut response = Response::ok(request.id, Reply::Teams { teams: teams.clone() });
                response.drain_until = drain_until;
                let answer = Frame::Response(response).to_line_for(format).unwrap();
                write.write_all(answer.as_bytes()).await.unwrap();
                line.clear();
            }
        });
    }
}

/// The activity of a home in `dir`, with the clock `clock` behind it.
fn activity_at(dir: &std::path::Path, clock: ManualClock) -> Activity {
    let home = agent_runtime::store::Home::new(
        &agent_core::config::AbsolutePath::try_from(dir.to_str().unwrap().to_owned()).unwrap(),
    );
    let mut activity = Activity::new(home, Zone::Fixed(UtcOffset::UTC));
    activity.clock = SharedClock::new(clock);
    activity
}

#[tokio::test]
async fn status_says_draining_while_a_lease_is_active() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let until = at(120);
    let server = tokio::spawn(serve_draining(listener, listed_team(), Some(until)));
    let mut connection = Connection::connect(&path).await.unwrap();
    let clock = ManualClock::new(at(0));
    let activity = activity_at(dir.path(), clock.clone());

    let mut out = Vec::new();
    status_shown(&mut connection, None, &activity, Detail::Short, &mut out)
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("draining for a restart until 19:17\n"),
        "the status line names the end of the drain: {text}"
    );

    let mut json = Vec::new();
    status_json_at(&mut connection, None, at(0), &mut json).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let teams = value.as_array().expect("the JSON status stays an array of teams");
    assert_eq!(teams.len(), 1, "{value}");
    assert_eq!(
        teams[0]["draining_until"],
        serde_json::to_value(until).unwrap(),
        "each team carries the end of the drain while it is active: {value}"
    );

    clock.advance(time::Duration::seconds(200));
    let mut expired_text = Vec::new();
    status_shown(&mut connection, None, &activity, Detail::Short, &mut expired_text)
        .await
        .unwrap();
    let expired_text = String::from_utf8(expired_text).unwrap();
    assert!(
        !expired_text.contains("draining for a restart"),
        "an expired lease no longer shows: {expired_text}"
    );

    let mut expired_json = Vec::new();
    status_json_at(&mut connection, None, at(200), &mut expired_json)
        .await
        .unwrap();
    let expired: serde_json::Value = serde_json::from_slice(&expired_json).unwrap();
    assert!(
        expired[0].get("draining_until").is_none(),
        "an expired lease adds no drain field: {expired}"
    );
    server.abort();
}
