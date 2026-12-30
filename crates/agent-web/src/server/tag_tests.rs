//! POSTs of a device that `tailscale serve` gives no login for: let in by the tags of the device (`[web] allowed_tags`).

use std::str::FromStr;

use agent_core::config::{TailscaleLogin, TailscaleTag};
use axum::http::{HeaderMap, HeaderValue};

use super::{AuthLayerState, PostRefusal, authorize};
use crate::tailnet::tests::fake_tailscaled;

/// Who may post: `logins` and the devices tagged `tag:trusted`, asked of the tailscaled on `socket`.
fn trusting(logins: &[&str], socket: &std::path::Path) -> AuthLayerState {
    AuthLayerState {
        allowed: logins
            .iter()
            .map(|login| TailscaleLogin::from_str(login).unwrap())
            .collect(),
        tags: vec![TailscaleTag::from_str("tag:trusted").unwrap()],
        socket: socket.to_path_buf(),
    }
}

/// The headers `tailscale serve` gives a POST of the dashboard from `forwarded`, with no login.
fn served_from(forwarded: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("Host", HeaderValue::from_static("dash.example.ts.net:8787"));
    headers.insert("Origin", HeaderValue::from_static("https://dash.example.ts.net:8787"));
    headers.insert("X-Forwarded-For", HeaderValue::from_str(forwarded).unwrap());
    headers
}

#[tokio::test]
async fn a_trusted_device_may_post_and_acts_as_the_device_and_its_tag() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    fake_tailscaled(&socket, "laptop", &["tag:importantm", "tag:trusted"]);

    let identity = authorize(&trusting(&[], &socket), &served_from("100.64.0.9")).await;

    assert_eq!(identity, Ok(Some("laptop@tag:trusted".to_owned())));
}

#[tokio::test]
async fn a_device_without_an_allowed_tag_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    fake_tailscaled(&socket, "kiosk", &["tag:limited"]);

    let refusal = authorize(&trusting(&[], &socket), &served_from("100.64.0.9")).await;

    assert_eq!(refusal, Err(PostRefusal::DeviceNotAllowed("kiosk".to_owned())));
}

#[tokio::test]
async fn a_trusted_device_with_a_wrong_origin_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    fake_tailscaled(&socket, "laptop", &["tag:trusted"]);
    let mut headers = served_from("100.64.0.9");
    headers.insert("Origin", HeaderValue::from_static("https://elsewhere.example.com"));

    let refusal = authorize(&trusting(&[], &socket), &headers).await;

    assert_eq!(refusal, Err(PostRefusal::WrongOrigin));
}

#[tokio::test]
async fn the_last_forwarded_address_is_the_one_asked() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    let asked = fake_tailscaled(&socket, "laptop", &["tag:trusted"]);

    let identity = authorize(&trusting(&[], &socket), &served_from("203.0.113.7, 100.64.0.9")).await;

    assert_eq!(identity, Ok(Some("laptop@tag:trusted".to_owned())));
    assert_eq!(
        asked.lock().unwrap().as_slice(),
        ["GET /localapi/v0/whois?addr=100.64.0.9 HTTP/1.0"]
    );
}

#[tokio::test]
async fn a_post_without_a_forwarded_address_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    let mut headers = served_from("100.64.0.9");
    headers.remove("X-Forwarded-For");

    let refusal = authorize(&trusting(&[], &socket), &headers).await;

    assert_eq!(refusal, Err(PostRefusal::NoTailnetAddress));
}

#[tokio::test]
async fn a_listed_login_posts_without_asking_tailscaled() {
    let directory = tempfile::tempdir().unwrap();
    let absent = directory.path().join("absent.sock");
    let mut headers = served_from("100.64.0.9");
    headers.insert("Tailscale-User-Login", HeaderValue::from_static("you@example.com"));

    let identity = authorize(&trusting(&["you@example.com"], &absent), &headers).await;

    assert_eq!(identity, Ok(Some("you@example.com".to_owned())));
}

#[tokio::test]
async fn without_allowed_tags_a_post_without_a_login_is_refused_as_before() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    let asked = fake_tailscaled(&socket, "laptop", &["tag:trusted"]);
    let auth = AuthLayerState {
        tags: Vec::new(),
        ..trusting(&["you@example.com"], &socket)
    };

    let refusal = authorize(&auth, &served_from("100.64.0.9")).await;

    assert_eq!(refusal, Err(PostRefusal::NoTailscaleLogin));
    assert!(asked.lock().unwrap().is_empty());
}
