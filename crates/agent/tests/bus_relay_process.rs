//! Process contract of the hidden bus relay, independent of daemon configuration.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::process::{Child, Command};
use tokio::time::timeout;

/// Starts an isolated relay with piped streams and no inherited environment.
fn relay(socket: &Path) -> io::Result<Child> {
    Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("_bus-relay")
        .arg(socket)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

#[tokio::test]
async fn missing_socket_prints_one_line_and_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    let child = relay(&dir.path().join("absent.sock")).unwrap();
    let output = timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(error.lines().count(), 1);
    assert!(error.starts_with("the bus of this run is not available: "));
}

#[tokio::test]
async fn relay_copies_binary_data_and_exits_when_peer_closes_with_stdin_open() {
    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut child = relay(&socket).unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let payload: Vec<u8> = (0..=255).cycle().take(262_144).collect();
        let mut received = vec![0; payload.len()];
        let peer = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0; payload.len()];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request, payload);
            stream.write_all(&request).await.unwrap();
        };
        let send = async {
            input.write_all(&payload).await.unwrap();
        };
        let receive = async {
            output.read_exact(&mut received).await.unwrap();
        };
        tokio::join!(peer, send, receive);
        assert_eq!(received, payload);
        let result = child.wait_with_output().await.unwrap();
        assert_eq!(result.status.code(), Some(0));
        assert_eq!(result.stderr, Vec::<u8>::new());
        drop(input);
    })
    .await
    .expect("relay must finish after peer EOF even with stdin open");
}

#[tokio::test]
async fn relay_exits_when_stdin_closes_with_peer_open() {
    timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut child = relay(&socket).unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().await.unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stderr, Vec::<u8>::new());
        drop(peer);
    })
    .await
    .expect("relay must finish after stdin EOF even with peer open");
}

#[tokio::test]
async fn relay_is_hidden_from_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("--help")
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(!String::from_utf8(output.stdout).unwrap().contains("_bus-relay"));
}
