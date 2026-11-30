//! Startup through the public command, isolated from the running installation.

use std::process::Stdio;
use std::time::Duration;

use agent_core::history::MaxTextBytes;
use agent_core::state::State;
use agent_runtime::history::HistoryDb;
use tokio::process::Command;

/// Creates the files of an isolated dashboard home.
fn home(port: u16) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"127.0.0.1:{port}\"\n"),
    )?;
    std::fs::write(directory.path().join("state.json"), State::default().to_json()?)?;
    let database = HistoryDb::open(&directory.path().join("history.db"), MaxTextBytes::default())?;
    drop(database);
    Ok(directory)
}

#[tokio::test]
async fn a_missing_agents_home_is_an_error_at_start() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing");
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new(env!("CARGO_BIN_EXE_agent-web"))
            .arg("serve")
            .env("AGENTS_HOME", &missing)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains(missing.to_str().unwrap())
    );
    assert!(!missing.exists());
}

#[tokio::test]
async fn listen_comes_from_the_configuration() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let directory = home(address.port()).unwrap();
    let before: Vec<_> = ["agents.toml", "state.json", "history.db"]
        .map(|file| (file, std::fs::read(directory.path().join(file)).unwrap()))
        .into_iter()
        .collect();
    drop(listener);
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-web"))
        .arg("serve")
        .env("AGENTS_HOME", directory.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            if let Some(status) = child.try_wait().unwrap() {
                return Err(format!("server exited before answering: {status}"));
            }
            match client.get(format!("http://{address}/")).send().await {
                Ok(response) => return Ok(response),
                Err(error) if error.is_connect() => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    })
    .await;
    if child.try_wait().unwrap().is_none() {
        child.kill().await.unwrap();
    }
    child.wait().await.unwrap();
    let response = result.expect("server becomes reachable").expect("server answers");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(response.text().await.unwrap().contains("id=\"dashboard\""));
    for (file, bytes) in before {
        assert_eq!(
            std::fs::read(directory.path().join(file)).unwrap(),
            bytes,
            "{file} changed"
        );
    }
    let mut files: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(
        files,
        ["agents.toml", "history.db", "state.json"].map(std::ffi::OsString::from)
    );
}

#[tokio::test]
async fn startup_rejects_missing_non_text_and_relative_home() {
    for value in [None, Some(std::ffi::OsString::from("relative")), {
        use std::os::unix::ffi::OsStringExt;
        Some(std::ffi::OsString::from_vec(vec![255]))
    }] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-web"));
        command.arg("serve").env_remove("AGENTS_HOME").kill_on_drop(true);
        if let Some(value) = value {
            command.env("AGENTS_HOME", value);
        }
        let output = tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr).unwrap().contains("AGENTS_HOME"));
    }
}

#[tokio::test]
async fn startup_rejects_invalid_configuration_and_occupied_listen_address() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let directory = home(listener.local_addr().unwrap().port()).unwrap();
    for invalid in [false, true] {
        if invalid {
            std::fs::write(directory.path().join("agents.toml"), "[web]\nlisten = \"0.0.0.0:8787\"").unwrap();
        }
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            Command::new(env!("CARGO_BIN_EXE_agent-web"))
                .arg("serve")
                .env("AGENTS_HOME", directory.path())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.status.success());
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(
            message.contains(if invalid { "agents.toml" } else { "127.0.0.1:" }),
            "{message}"
        );
    }
}
