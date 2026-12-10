use super::*;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

#[tokio::test]
async fn private_listener_handles_serial_connections_and_unlinks_after_stop() {
    let root = tempfile::tempdir().unwrap();
    let socket = socket_path(root.path(), "t").unwrap();
    let inputs = Inputs {
        program: "/usr/bin/cat".into(),
        environment: BTreeMap::new(),
    };
    let host = Host::bind(inputs, &socket, vec![], CancellationToken::new()).unwrap();
    assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);
    for _ in 0..2 {
        let mut connection = UnixStream::connect(&socket).await.unwrap();
        connection.write_all(b"board response\n").await.unwrap();
        let mut answer = [0; 15];
        tokio::time::timeout(Duration::from_secs(5), connection.read_exact(&mut answer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&answer, b"board response\n");
    }
    let connection = UnixStream::connect(&socket).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), host.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(!socket.exists());
    drop(connection);
}

#[test]
fn socket_path_limit_names_the_refused_path() {
    let home = PathBuf::from(format!("/{}", "x".repeat(107)));
    let error = socket_path(&home, "task").unwrap_err();
    assert!(error.to_string().contains(home.to_str().unwrap()));
    let home = PathBuf::from("/tmp");
    let Ok(_) = socket_path(&home, "task") else {
        panic!("the call failed")
    };
}

#[tokio::test]
async fn second_connection_waits_until_the_first_one_closes() {
    let root = tempfile::tempdir().unwrap();
    let socket = socket_path(root.path(), "t").unwrap();
    let inputs = Inputs {
        program: "/usr/bin/cat".into(),
        environment: BTreeMap::new(),
    };
    let host = Host::bind(inputs, &socket, vec![], CancellationToken::new()).unwrap();
    let mut first = UnixStream::connect(&socket).await.unwrap();
    first.write_all(b"first\n").await.unwrap();
    let mut answer = [0; 6];
    tokio::time::timeout(Duration::from_secs(5), first.read_exact(&mut answer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&answer, b"first\n");
    let mut second = UnixStream::connect(&socket).await.unwrap();
    second.write_all(b"second\n").await.unwrap();
    let mut waiting = [0; 7];
    // The first connection is still open, so the second one must not be served yet: nothing arrives within the bound.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), second.read_exact(&mut waiting))
            .await
            .is_err(),
        "the second connection was served while the first was open"
    );
    drop(first);
    tokio::time::timeout(Duration::from_secs(5), second.read_exact(&mut waiting))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&waiting, b"second\n");
    tokio::time::timeout(Duration::from_secs(5), host.stop())
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn socket_path_accepts_107_bytes_and_refuses_108() {
    // "/sockets/bus-t.sock" is 19 bytes, so the home below makes the socket path exactly 107 or 108 bytes long.
    let at_limit = PathBuf::from(format!("/{}", "h".repeat(107 - 19 - 1)));
    let Ok(path) = socket_path(&at_limit, "t") else {
        panic!("a 107-byte socket path was refused")
    };
    assert_eq!(path.as_os_str().len(), 107);
    let over_limit = PathBuf::from(format!("/{}", "h".repeat(108 - 19 - 1)));
    let Err(error) = socket_path(&over_limit, "t") else {
        panic!("a 108-byte socket path was accepted")
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn a_bus_killed_by_sigpipe_ends_only_its_connection() {
    // Each bus process answers one line and then dies by SIGPIPE, as agentbus does when its client closed
    // while an answer was pending. The host must serve the next connection with a fresh process.
    let root = tempfile::tempdir().unwrap();
    let socket = socket_path(root.path(), "t").unwrap();
    let inputs = Inputs {
        program: "/bin/sh".into(),
        environment: BTreeMap::new(),
    };
    let arguments = vec!["-c".into(), "read line; echo \"$line\"; kill -PIPE $$".into()];
    let host = Host::bind(inputs, &socket, arguments, CancellationToken::new()).unwrap();
    for line in [&b"one\n"[..], &b"two\n"[..]] {
        let mut connection = UnixStream::connect(&socket).await.unwrap();
        connection.write_all(line).await.unwrap();
        let mut answer = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), connection.read_to_end(&mut answer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer, line);
    }
    tokio::time::timeout(Duration::from_secs(5), host.stop())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_bus_that_exits_with_an_error_does_not_end_the_listener() {
    // The first bus process exits with status 1 without answering; later ones answer. The host must keep
    // accepting, so the restarted MCP server of the run gets its bus.
    let root = tempfile::tempdir().unwrap();
    let socket = socket_path(root.path(), "t").unwrap();
    let marker = root.path().join("first-started");
    let script = format!(
        "if [ -e '{0}' ]; then read line; echo \"$line\"; else touch '{0}'; exit 1; fi",
        marker.display()
    );
    let inputs = Inputs {
        program: "/bin/sh".into(),
        environment: BTreeMap::new(),
    };
    let host = Host::bind(
        inputs,
        &socket,
        vec!["-c".into(), script.into()],
        CancellationToken::new(),
    )
    .unwrap();
    let first = UnixStream::connect(&socket).await.unwrap();
    drop(first);
    let mut second = UnixStream::connect(&socket).await.unwrap();
    second.write_all(b"second\n").await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), second.read_to_end(&mut answer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer, b"second\n");
    tokio::time::timeout(Duration::from_secs(5), host.stop())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn bind_replaces_a_socket_left_by_a_stopped_daemon() {
    // A killed daemon leaves its socket file behind; the next start of the run must still bind it.
    let root = tempfile::tempdir().unwrap();
    let socket = socket_path(root.path(), "t").unwrap();
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());
    let inputs = Inputs {
        program: "/usr/bin/cat".into(),
        environment: BTreeMap::new(),
    };
    let host = Host::bind(inputs, &socket, vec![], CancellationToken::new()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), host.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(!socket.exists());
}

#[test]
fn a_recorded_failure_is_seen_until_it_is_forgotten() {
    // The failure of a run's hosted bus must be seen by the settlement of that run and then cleared for the next one.
    let failures = HostFailures::default();
    let task: agent_core::ids::TaskId = "task-20261209-155928-kp9n".parse().unwrap();
    assert!(!failed_in_run(&failures, &task));
    record_failure(&failures, &task);
    assert!(failed_in_run(&failures, &task));
    forget_failure(&failures, &task);
    assert!(!failed_in_run(&failures, &task));
}
