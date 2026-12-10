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
