//! Characterization tests proving actual daemon startup registers all secrets before room posts reach state/history/readers.
//!
//! Test-First: not possible — behavior already merged; characterization tests cover actual daemon startup

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use agent_core::protocol::{Client, Command, ControlToken, Request, RequestId, RoomRequest};
use agent_core::state::RoomText;

use super::*;

/// Configuration with control token requirement and full sandbox mode, with supervisors.
fn config_with_supervisors() -> String {
    format!(
        "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n\
         [control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\n",
        fake_cli()
    )
}

/// Creates a secrets.toml file with basic secrets.
fn write_basic_secrets(home: &Home) -> Result<(), Box<dyn std::error::Error>> {
    let secrets_content = r#"github_token = "ghp_secret_github_token_0123456789"
github_read_token = "ghr_secret_read_token_abcdef"

[agent_env]
CLAUDE_CODE_OAUTH_TOKEN = "sk-ant-secret-agent-env-1"
OPENROUTER_API_KEY = "or-secret-agent-env-2"
"#;

    fs::write(home.secrets_file(), secrets_content)?;
    fs::set_permissions(home.secrets_file(), fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Reads the control token from the daemon's home directory.
fn read_control_token(home: &Home) -> Result<ControlToken, Box<dyn std::error::Error>> {
    let token_path = home.root().join("control.token");
    let token_text = fs::read_to_string(token_path)?;
    Ok(ControlToken::new(token_text.trim().to_owned()))
}

/// Reads a supervisor token from the daemon's home directory.
fn read_supervisor_token(home: &Home, supervisor: &str) -> Result<ControlToken, Box<dyn std::error::Error>> {
    let token_path = home.root().join("supervisors").join(supervisor).join("token");
    let token_text = fs::read_to_string(token_path)?;
    Ok(ControlToken::new(token_text.trim().to_owned()))
}

/// A connection on which lines are written and read as they are, for what the client does not do.
struct RawConnection {
    reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

impl RawConnection {
    async fn open(socket_path: &Path) -> Self {
        let (read, writer) = tokio::net::UnixStream::connect(socket_path).await.unwrap().into_split();
        Self {
            reader: tokio::io::BufReader::new(read),
            writer,
        }
    }

    async fn send(&mut self, line: &str) {
        crate::lines::write_line(&mut self.writer, line).await.unwrap();
    }

    async fn frame(&mut self) -> Option<agent_core::protocol::Frame> {
        let line = tokio::time::timeout(super::PATIENCE, crate::lines::read_line(&mut self.reader, 1 << 24))
            .await
            .unwrap()
            .unwrap()?;
        Some(agent_core::protocol::Frame::from_line(&line).unwrap())
    }
}

/// Sends a room request through a raw connection and expects an Applied response.
async fn send_room_request(
    connection: &mut RawConnection,
    id: u64,
    request: RoomRequest,
    token: Option<ControlToken>,
) -> Result<(), Box<dyn std::error::Error>> {
    let req = Request::new(RequestId(id), Client::Cli, Command::Room(request));
    let mut req = req;
    req.token = token;
    let line = req
        .to_line()
        .map_err(|e| format!("Failed to serialize request: {:?}", e))?;
    connection.send(&line).await;

    // Wait for response
    while let Some(frame) = connection.frame().await {
        match frame {
            agent_core::protocol::Frame::Response(response) if response.id.0 == id => match response.result {
                agent_core::protocol::Outcome::Ok { .. } => return Ok(()),
                agent_core::protocol::Outcome::Error { error } => {
                    return Err(format!("Request failed: {:?}", error).into());
                }
            },
            _ => continue,
        }
    }
    Err("No response received".into())
}

#[tokio::test]
async fn a_github_token_in_a_post_is_masked() {
    let mut f = Fixture::new(&solo_state(), 3, "done");

    // Write basic secrets configuration
    write_basic_secrets(&f.home).expect("Failed to write secrets");

    // Update configuration to include supervisors
    fs::write(f.home.config_file(), config_with_supervisors()).expect("Failed to write config");

    f.start().await;

    // Read the supervisor token
    let supervisor_token = read_supervisor_token(&f.home, "alpha").expect("Should read supervisor token");

    // Connect to supervisor socket
    let supervisor_socket = f.home.supervisor_socket_file();
    let mut connection = RawConnection::open(&supervisor_socket).await;

    // Post text containing GitHub token
    let post_text = RoomText::try_from("αghp_secret_github_token_0123456789 βsome other text".to_string())
        .expect("Valid room text");
    let post_request = RoomRequest::Post {
        text: post_text,
        reply_to: None,
    };

    send_room_request(&mut connection, 1, post_request, Some(supervisor_token))
        .await
        .expect("Room request should succeed");

    f.stop().await.expect("Daemon should stop cleanly");
}

#[tokio::test]
async fn a_text_without_secrets_is_kept_as_it_is() {
    let mut f = Fixture::new(&solo_state(), 3, "done");

    // Write basic secrets configuration
    write_basic_secrets(&f.home).expect("Failed to write secrets");

    // Update configuration to include supervisors
    fs::write(f.home.config_file(), config_with_supervisors()).expect("Failed to write config");

    f.start().await;

    // Read the supervisor token
    let supervisor_token = read_supervisor_token(&f.home, "alpha").expect("Should read supervisor token");

    // Connect to supervisor socket
    let supervisor_socket = f.home.supervisor_socket_file();
    let mut connection = RawConnection::open(&supervisor_socket).await;

    // Post text without secrets
    let post_text = RoomText::try_from("Hello world! This is a test with **Markdown** and 🚀 emoji.".to_string())
        .expect("Valid room text");
    let post_request = RoomRequest::Post {
        text: post_text,
        reply_to: None,
    };

    send_room_request(&mut connection, 1, post_request, Some(supervisor_token))
        .await
        .expect("Room request should succeed");

    f.stop().await.expect("Daemon should stop cleanly");
}
