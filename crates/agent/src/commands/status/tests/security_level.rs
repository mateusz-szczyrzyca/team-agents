//! The security header is visible only when strict confinement is configured.

use agent_core::config::AbsolutePath;
use agent_core::local_time::Zone;
use agent_core::protocol::{Frame, Reply, Request, Response};
use agent_runtime::store::Home;
use time::UtcOffset;

use super::{Activity, Detail, of_this_build, status_running_shown, status_shown, versions};
use crate::client::Connection;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

#[tokio::test]
async fn status_shows_the_strict_level() {
    for (security, header) in [
        ("", ""),
        ("[security]\nlevel = \"normal\"\n", ""),
        ("[security]\nlevel = \"strict\"\n", "security: strict\n"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
        let home = Home::new(&path);
        std::fs::write(home.config_file(), format!("[sandbox]\nmode = \"full\"\n{security}")).unwrap();
        let activity = Activity::new(home, Zone::Fixed(UtcOffset::UTC));
        let socket = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() != 0 {
                let (request, format) = Request::from_line_negotiated(&line).unwrap();
                let response = Frame::Response(Response::ok(request.id, Reply::Teams { teams: Vec::new() }))
                    .to_line_for(format)
                    .unwrap();
                write.write_all(response.as_bytes()).await.unwrap();
                line.clear();
            }
        });
        let mut connection = Connection::connect(&socket).await.unwrap();
        let prefix = versions::block(&of_this_build(), None);
        let mut out = Vec::new();

        status_shown(&mut connection, None, &activity, Detail::Tasks, &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), format!("{prefix}{header}no teams\n"));

        let mut running = Vec::new();
        status_running_shown(&mut connection, &activity, Detail::Tasks, &mut running)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(running).unwrap(),
            format!("{prefix}{header}no team has an open round\n")
        );
        drop(connection);
        server.await.unwrap();
    }
}

#[tokio::test]
async fn targeted_status_omits_the_global_security_header() {
    use agent_core::protocol::Target;

    for level in ["normal", "strict"] {
        let dir = tempfile::tempdir().unwrap();
        let path = AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
        let home = Home::new(&path);
        std::fs::write(
            home.config_file(),
            format!("[sandbox]\nmode = \"full\"\n[security]\nlevel = \"{level}\"\n"),
        )
        .unwrap();
        let task = "task-20261111-153002-k3x9".parse().unwrap();
        let context = super::context_line(&home, &task);
        let snapshots = super::snapshots::snapshot_count_line(&home, &task);
        let activity = Activity::new(home, Zone::Fixed(UtcOffset::UTC));
        let socket = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() != 0 {
                let (request, format) = Request::from_line_negotiated(&line).unwrap();
                let response = Frame::Response(Response::ok(request.id, Reply::Teams { teams: Vec::new() }))
                    .to_line_for(format)
                    .unwrap();
                write.write_all(response.as_bytes()).await.unwrap();
                line.clear();
            }
        });
        let mut connection = Connection::connect(&socket).await.unwrap();
        for (target, expected) in [
            (
                Target::Team("team-20261111-153001-q1w2".parse().unwrap()),
                "no teams\n".to_owned(),
            ),
            (Target::Task(task), format!("no teams\n{context}{snapshots}")),
        ] {
            let mut out = Vec::new();
            status_shown(&mut connection, Some(target), &activity, Detail::Tasks, &mut out)
                .await
                .unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), expected);
        }
        drop(connection);
        server.await.unwrap();
    }
}
