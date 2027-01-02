//! Command-line parsing, requests and output for blind votes.
use super::*;
use crate::testing::{Answer, FakeDaemon};
use agent_core::protocol::{Frame, Reply, Response};

async fn execute(dir: &tempfile::TempDir, args: &[&str]) -> (Result<(), CommandError>, String) {
    let Invocation::Steer(steer) = parse_invocation(std::iter::once("agent").chain(args.iter().copied())).unwrap()
    else {
        panic!("expected a steering command")
    };
    let environment = Environment::new(Some(dir.path().as_os_str().to_owned()));
    let mut out = Vec::new();
    let result = execute_steer(&environment, steer, &mut out).await;
    (result, String::from_utf8(out).unwrap())
}

#[test]
fn voting_commands_validate_arguments() {
    for args in [
        vec!["vote", "P-1", "yes", "--reason", "agreed"],
        vec!["vote", "P-2", "no", "--reason", "unsafe"],
        vec!["proposals"],
    ] {
        parse_invocation(std::iter::once("agent").chain(args)).expect("valid voting arguments are accepted");
    }
    for args in [
        vec!["vote", "P-1", "maybe", "--reason", "x"],
        vec!["vote", "P-0", "yes", "--reason", "x"],
        vec!["vote", "P-1", "yes"],
    ] {
        parse_invocation(std::iter::once("agent").chain(args)).expect_err("invalid voting arguments are rejected");
    }
}

#[tokio::test]
async fn vote_sends_the_validated_request_and_acknowledges_it() {
    for yes in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), move |request| {
            assert_eq!(
                serde_json::to_value(&request.command).unwrap(),
                serde_json::json!({"command":"vote","proposal":"P-1","yes":yes,"reason":"because"})
            );
            Answer::Lines(vec![
                Frame::Response(Response::ok(
                    request.id,
                    Reply::Applied {
                        tasks: vec![],
                        entry: None,
                    },
                ))
                .to_line()
                .unwrap(),
            ])
        });
        let (result, output) = execute(
            &dir,
            &["vote", "P-1", if yes { "yes" } else { "no" }, "--reason", "because"],
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(output, "voted P-1\n");
        assert_eq!(daemon.requests().len(), 1);
    }
}

#[tokio::test]
async fn proposals_prints_the_daemons_filtered_view() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| {
        assert!(matches!(request.command, agent_core::protocol::Command::Proposals));
        let reply: Reply = serde_json::from_value(serde_json::json!({"kind":"proposals","proposals":[{"proposal":{"id":"P-1","by":"alpha","command":{"command":"pause","target":{"task":"task-20260101-000000-aaaa"}},"reason":"","at":"2026-01-01T00:00:00Z","votes":[{"by":"supervisor:beta","yes":false,"reason":"my reason","at":"2026-01-01T00:00:00Z"}]},"missing":1,"resolved":false}]})).unwrap();
        Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
        ])
    });
    let (result, output) = execute(&dir, &["proposals"]).await;
    assert!(result.is_ok(), "{result:?}");
    for value in [
        "P-1",
        "pause",
        "task-20260101-000000-aaaa",
        "1 missing",
        "supervisor:beta",
        "no",
        "my reason",
    ] {
        assert!(output.contains(value), "{output}");
    }
    assert_eq!(daemon.requests().len(), 1);
}

#[tokio::test]
async fn a_vote_reason_is_checked_before_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let reason = "x".repeat(16_385);
    let (result, _) = execute(&dir, &["vote", "P-1", "yes", "--reason", &reason]).await;
    assert!(
        matches!(
            result,
            Err(CommandError::Proposals(
                crate::commands::proposals::ProposalsError::Text(_)
            ))
        ),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_vote_waits_for_the_command_that_an_approval_starts() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), |request| Answer::After {
        // Slower than the ordinary request timeout: the daemon answers once the approved command has finished.
        wait: std::time::Duration::from_secs(31),
        lines: vec![
            Frame::Response(Response::ok(request.id, Reply::Proposals { proposals: Vec::new() }))
                .to_line()
                .unwrap(),
        ],
    });
    let (result, output) = execute(&dir, &["vote", "P-1", "yes", "--reason", "approved"]).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(output.contains("voted P-1"), "{output}");
    assert_eq!(daemon.requests().len(), 1);
}
