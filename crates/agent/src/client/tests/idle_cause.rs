//! Negotiation of protocol-thirteen status replies (`IdleCause`) and fallback to older daemons.

use super::*;
use agent_core::protocol::{ItemCounts, ReplyFormat, TeamSummary};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

fn summary() -> TeamSummary {
    TeamSummary {
        id: "team-20261208-191135-a1b2".parse().unwrap(),
        repo: "sample".parse().unwrap(),
        short_desc: None,
        created_at: "2026-12-08T19:11:35Z".parse().unwrap(),
        merge: agent_core::state::MergeMode::Autopilot,
        items: ItemCounts::default(),
        rounds: Vec::new(),
        splits: Vec::new(),
        part_assignments: std::collections::BTreeMap::new(),
        tier_waits: std::collections::BTreeMap::new(),
        members: Vec::new(),
        activities: Vec::new(),
        task_plans: std::collections::BTreeMap::new(),
        shares: Vec::new(),
        start_hold: None,
        acceptance: None,
    }
}

async fn serve(listener: UnixListener, supported: u64) -> Vec<u64> {
    let mut versions = Vec::new();
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            let version = value["protocol"].as_u64().unwrap();
            versions.push(version);
            if version > supported {
                let refusal = Frame::Response(Response::error(
                    RequestId(0),
                    Failure {
                        kind: FailureKind::Invalid,
                        message: "unsupported protocol".into(),
                    },
                ))
                .to_line()
                .unwrap();
                write.write_all(refusal.as_bytes()).await.unwrap();
                break;
            }
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let response = Frame::Response(Response::ok(request.id, Reply::Teams { teams: vec![summary()] }))
                .to_line_for(format)
                .unwrap();
            write.write_all(response.as_bytes()).await.unwrap();
            line.clear();
        }
        if versions.last() == Some(&supported) {
            return versions;
        }
    }
}

#[tokio::test]
async fn status_speaks_protocol_thirteen_when_the_daemon_does() {
    let directory = tempfile::tempdir().unwrap();
    let path = socket(&directory);
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(serve(listener, 13));
    let mut connection = Connection::connect(&path).await.unwrap();
    let reply = connection.request_status(Client::Cli, status()).await.unwrap();
    assert_eq!(reply, Reply::Teams { teams: vec![summary()] });
    assert_eq!(connection.format, Some(ReplyFormat::IdleCause));
    drop(connection);
    assert_eq!(server.await.unwrap(), vec![8, 11, 13]);
}

#[tokio::test]
async fn status_keeps_protocol_eleven_when_the_daemon_refuses_thirteen() {
    let directory = tempfile::tempdir().unwrap();
    let path = socket(&directory);
    let listener = UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(serve(listener, 11));
    let mut connection = Connection::connect(&path).await.unwrap();
    let reply = connection.request_status(Client::Cli, status()).await.unwrap();
    assert_eq!(reply, Reply::Teams { teams: vec![summary()] });
    assert_eq!(connection.format, Some(ReplyFormat::Shares));
    drop(connection);
    server.abort();
}
