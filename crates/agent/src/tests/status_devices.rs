//! `agent status --devices` through the command: the device lines, and with `--json` the object of the devices.

use agent_core::config::CheckName;
use agent_core::protocol::{Frame, Reply, Request, ResourceStatus, Response, TeamSummary};

use super::*;
use crate::fixtures::team_state;

/// The two devices the fake daemon reports: one free, one whose device is missing.
fn devices() -> Vec<ResourceStatus> {
    vec![
        ResourceStatus {
            name: CheckName::try_from(String::from("rp2350")).unwrap(),
            holder: None,
            waiting: 0,
            missing: None,
        },
        ResourceStatus {
            name: CheckName::try_from(String::from("bench")).unwrap(),
            holder: None,
            waiting: 0,
            missing: Some(String::from("/dev/ttyACM1")),
        },
    ]
}

/// A fake daemon that answers every request in the format the request asks for, with one team and the devices.
async fn serve(listener: tokio::net::UnixListener) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let teams = vec![TeamSummary::from(&team_state().teams()[0])];
    let resources = devices();
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let teams = teams.clone();
        let resources = resources.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() != 0 {
                let (request, format) = Request::from_line_negotiated(&line).unwrap();
                let mut response = Response::ok(request.id, Reply::Teams { teams: teams.clone() });
                response.resources = resources.clone();
                let answer = Frame::Response(response).to_line_for(format).unwrap();
                write.write_all(answer.as_bytes()).await.unwrap();
                line.clear();
            }
        });
    }
}

/// The `Command::Status` with `--devices`, and `json` as the flag `--json` of it.
fn devices_command(json: bool) -> Command {
    Command::Status(StatusArgs {
        devices: true,
        target: None,
        running: false,
        task: false,
        investigators: false,
        accounts: false,
        json,
    })
}

#[tokio::test]
async fn the_command_prints_the_device_lines_without_json() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::UnixListener::bind(dir.path().join("agent.sock")).unwrap();
    let server = tokio::spawn(serve(listener));
    let environment = Environment::new(Some(std::ffi::OsString::from(dir.path())));
    let mut out = Vec::new();

    execute(&environment, devices_command(false), &mut out).await.unwrap();
    server.abort();

    assert_eq!(
        String::from_utf8(out).unwrap(),
        "resource rp2350: free\nresource bench: unusable, /dev/ttyACM1 is missing\n"
    );
}

#[tokio::test]
async fn the_command_prints_the_devices_as_one_json_object() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::UnixListener::bind(dir.path().join("agent.sock")).unwrap();
    let server = tokio::spawn(serve(listener));
    let environment = Environment::new(Some(std::ffi::OsString::from(dir.path())));
    let mut out = Vec::new();

    execute(&environment, devices_command(true), &mut out).await.unwrap();
    server.abort();

    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(value["resources"].as_array().map(Vec::len), Some(2));
    assert_eq!(value["resources"][0]["name"], "rp2350");
    assert_eq!(value["resources"][1]["missing"], "/dev/ttyACM1");
}
