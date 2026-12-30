//! The whois of the local tailscaled, against a fake one on a temporary socket.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Device, WhoisError, device_of, whois};

/// A fake tailscaled on `socket` that answers every whois with a device named `name` carrying `tags`, and records each
/// request line it was asked.
pub(crate) fn fake_tailscaled(socket: &std::path::Path, name: &str, tags: &[&str]) -> Arc<Mutex<Vec<String>>> {
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let body = serde_json::json!({
        "Node": {"Name": format!("{name}.example.ts.net."), "ComputedName": name, "Tags": tags},
        "UserProfile": {"LoginName": "tagged-devices"},
    })
    .to_string();
    let seen = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let text = String::from_utf8_lossy(&request);
            seen.lock()
                .unwrap()
                .push(text.lines().next().unwrap_or_default().to_owned());
            let reply = format!(
                "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    asked
}

#[test]
fn a_whois_reply_gives_the_device_name_and_tags() {
    let reply = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"Node\":{\"Name\":\"Laptop.example.ts.net.\",\"Tags\":[\"tag:Trusted\",\"tag:other\"]},\"UserProfile\":{}}";

    let device = device_of(reply).unwrap();

    assert_eq!(
        device,
        Device {
            name: "laptop".to_owned(),
            tags: vec!["tag:trusted".to_owned(), "tag:other".to_owned()],
        }
    );
}

#[test]
fn a_device_of_a_user_has_no_tags() {
    let reply = b"HTTP/1.0 200 OK\r\n\r\n{\"Node\":{\"ComputedName\":\"phone\"},\"UserProfile\":{\"LoginName\":\"you@example.com\"}}";

    assert_eq!(device_of(reply).unwrap().tags, Vec::<String>::new());
}

#[test]
fn an_address_tailscaled_does_not_know_is_an_error() {
    let reply = b"HTTP/1.0 404 Not Found\r\nContent-Type: text/plain\r\n\r\nno match for IP:port\n";

    let error = device_of(reply).unwrap_err();

    assert!(
        matches!(&error, WhoisError::Status(status) if status.contains("404")),
        "{error}"
    );
}

#[tokio::test]
async fn whois_asks_the_local_api_for_the_address_over_its_socket() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    let asked = fake_tailscaled(&socket, "laptop", &["tag:trusted"]);

    let device = whois(&socket, "100.64.0.9".parse::<IpAddr>().unwrap()).await.unwrap();

    assert_eq!(device.name, "laptop");
    assert_eq!(device.tags, ["tag:trusted"]);
    assert_eq!(
        asked.lock().unwrap().as_slice(),
        ["GET /localapi/v0/whois?addr=100.64.0.9 HTTP/1.0"]
    );
}

#[tokio::test]
async fn a_missing_socket_is_an_error_naming_it() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("absent.sock");

    let error = whois(&socket, "100.64.0.9".parse::<IpAddr>().unwrap())
        .await
        .unwrap_err();

    assert!(error.to_string().contains("absent.sock"), "{error}");
}
