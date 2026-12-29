//! The real sandbox-exec hands room authority only to its carrying fake model.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use agent_runtime::sandbox::{KernelSupport, SANDBOX_UNAVAILABLE_EXIT, probe_kernel};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Runs a fake model through the production wrapper, with inherited and private authority separated.
async fn run_model(handover: Option<&str>) -> io::Result<std::process::Output> {
    let dir = tempfile::tempdir()?;
    let rules = dir.path().join("rules.json");
    std::fs::write(
        &rules,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "writable": [dir.path()],
            "readable": null,
            "scopes": []
        }))
        .map_err(io::Error::other)?,
    )?;
    let model = dir.path().join("fake-model.sh");
    std::fs::write(
        &model,
        "printf '%s\\n' \"${AGENT_ROOM_TURN-unset}\" \"${AGENT_ROOM_TURN_FROM_STDIN-unset}\"\n",
    )?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent"));
    command
        .args(["sandbox-exec", "--rules"])
        .arg(&rules)
        .args(["--", "/bin/sh"])
        .arg(&model)
        .env("AGENT_ROOM_TURN", "invented-inherited-authority")
        .env_remove("AGENT_ROOM_TURN_FROM_STDIN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if handover.is_some() {
        command.env("AGENT_ROOM_TURN_FROM_STDIN", "1");
    }
    let mut child = command.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing private stdin"))?;
    if let Some(credential) = handover {
        stdin.write_all(credential.as_bytes()).await?;
    }
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .map_err(io::Error::other)?
}

#[tokio::test]
async fn sandbox_exec_delivers_room_authority_only_to_the_carrying_fake_model() -> io::Result<()> {
    for (handover, expected) in [
        (
            Some("invented-carrying-authority"),
            "invented-carrying-authority\nunset\n",
        ),
        (None, "unset\nunset\n"),
        (Some(""), "unset\nunset\n"),
    ] {
        let output = run_model(handover).await?;
        let available = match probe_kernel() {
            KernelSupport::Landlock(caps) => caps.fs_write,
            KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => false,
        };
        if available {
            assert_eq!(output.status.code(), Some(0));
            assert_eq!(output.stdout, expected.as_bytes());
            assert!(
                !String::from_utf8(output.stderr)
                    .map_err(io::Error::other)?
                    .contains("invented-")
            );
        } else {
            assert_eq!(output.status.code(), Some(i32::from(SANDBOX_UNAVAILABLE_EXIT)));
            assert_eq!(output.stdout, b"");
        }
    }
    Ok(())
}
