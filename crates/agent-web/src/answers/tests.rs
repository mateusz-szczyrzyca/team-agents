//! Dashboard credentials against a stand-in daemon, without inheriting a CLI run identity.

use std::error::Error;
use std::path::Path;

use agent_core::config::AbsolutePath;
use agent_core::protocol::{AnswerInput, ControlToken, Response};
use tokio::net::UnixListener;

use super::*;

/// Errors from test setup and the stand-in socket server.
type TestError = Box<dyn Error + Send + Sync>;

fn home(path: &Path) -> Result<Home, TestError> {
    Ok(Home::new(
        &path
            .to_str()
            .ok_or("test path must be UTF-8")?
            .parse::<AbsolutePath>()?,
    ))
}

fn answer() -> Result<AnswerRequest, TestError> {
    Ok(AnswerRequest {
        task: "task-20261111-193002-k3x9".parse()?,
        number: NonZeroU32::new(1).ok_or("one is nonzero")?,
        answers: AnswerList::try_from(vec![AnswerInput {
            question: NonZeroU32::new(1).ok_or("one is nonzero")?,
            verdict: Verdict::from_text("ok")?.ok_or("nonempty verdict")?,
        }])?,
    })
}

#[tokio::test]
async fn dashboard_reads_the_current_owner_token_per_answer_and_omits_it_for_legacy_daemons() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let home = home(dir.path())?;
    let listener = UnixListener::bind(home.socket_file())?;
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..3 {
            let (stream, _) = listener.accept().await?;
            let (reader, mut writer) = stream.into_split();
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await?;
            let request = Request::from_line(&line)?;
            let Command::Answer(answer) = &request.command else {
                return Err("expected answer".into());
            };
            let response = Frame::Response(Response::ok(
                request.id,
                Reply::Applied {
                    tasks: vec![answer.task.clone()],
                    entry: None,
                },
            ))
            .to_line()?;
            writer.write_all(response.as_bytes()).await?;
            requests.push((request, line));
        }
        Ok::<_, TestError>(requests)
    });
    let login: TailscaleLogin = "you@example.com".parse()?;
    for value in [Some("owner-one"), Some("秘密-token"), None] {
        let path = dir.path().join("control.token");
        match value {
            Some(value) => tokio::fs::write(&path, value).await?,
            None => tokio::fs::remove_file(&path).await?,
        }
        assert!(matches!(
            send(&home, login.clone(), answer()?, ANSWER_TIMEOUT).await?,
            Submission::Accepted
        ));
    }
    let requests = server.await??;
    for ((request, line), value) in requests.into_iter().zip([Some("owner-one"), Some("秘密-token"), None]) {
        let mut expected = Request::new(
            RequestId(1),
            Client::Dashboard { login: login.clone() },
            Command::Answer(answer()?),
        );
        expected.token = value.map(|value| ControlToken::new(value.to_owned()));
        assert_eq!(request, expected);
        assert_eq!(line, expected.to_line()?);
        if value.is_none() {
            assert_eq!(
                line,
                concat!(
                    "{\"protocol\":3,\"id\":1,\"client\":{\"kind\":\"dashboard\",\"login\":\"you@example.com\"},",
                    "\"request\":{\"command\":\"answer\",\"task\":\"task-20261111-193002-k3x9\",\"number\":1,",
                    "\"answers\":[{\"question\":1,\"verdict\":\"ok\"}]}}\n"
                )
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn unreadable_dashboard_token_is_a_path_specific_error_before_connecting() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let home = home(dir.path())?;
    let path = dir.path().join("control.token");
    tokio::fs::create_dir(&path).await?;
    let error = send(&home, "you@example.com".parse()?, answer()?, ANSWER_TIMEOUT)
        .await
        .unwrap_err();
    assert!(matches!(error, DaemonError::Token { path: failed, .. } if failed == path));
    Ok(())
}

#[tokio::test]
async fn malformed_or_oversized_dashboard_token_is_rejected_without_leaking_its_contents() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let home = home(dir.path())?;
    let path = dir.path().join("control.token");
    for value in [vec![255], vec![b'a'; 4097]] {
        tokio::fs::write(&path, value).await?;
        let error = send(&home, "you@example.com".parse()?, answer()?, ANSWER_TIMEOUT)
            .await
            .unwrap_err();
        assert!(matches!(error, DaemonError::Token { path: failed, source }
            if failed == path && source.kind() == std::io::ErrorKind::InvalidData));
    }
    Ok(())
}

#[tokio::test]
async fn dashboard_sends_the_full_token_at_the_exact_byte_limit() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let home = home(dir.path())?;
    let token = "a".repeat(4096);
    tokio::fs::write(dir.path().join("control.token"), &token).await?;
    let listener = UnixListener::bind(home.socket_file())?;
    let server = async {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).await?;
        let request = Request::from_line(&line)?;
        let response = Frame::Response(Response::ok(
            request.id,
            Reply::Applied {
                tasks: vec![answer()?.task],
                entry: None,
            },
        ))
        .to_line()?;
        writer.write_all(response.as_bytes()).await?;
        Ok::<_, TestError>(request)
    };
    let (submission, request) = tokio::join!(
        send(&home, "you@example.com".parse()?, answer()?, ANSWER_TIMEOUT),
        tokio::time::timeout(ANSWER_TIMEOUT, server),
    );
    assert!(matches!(submission?, Submission::Accepted));
    assert_eq!(request??.token, Some(ControlToken::new(token)));
    Ok(())
}
