//! The live updates: the `/events` stream, the layout that listens to it, and the 404 of an unknown fragment.

use std::error::Error;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_core::state::State;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

/// A dashboard served on a real listener, stopped when dropped.
struct Served {
    /// The address the listener answers on.
    address: std::net::SocketAddr,
    /// The task running the server; aborted when the test ends, since an open event stream never ends by itself.
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// Starts the dashboard of `home` on `127.0.0.1` with a port the system chooses.
async fn serve(home: &Home) -> Result<Served, Box<dyn Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let router = router_with_home(home.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(Served { address, server })
}

/// A temporary home with the files the dashboard reads.
fn home() -> Result<(tempfile::TempDir, Home), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory
        .path()
        .to_str()
        .ok_or("non-UTF-8 temp path")?
        .parse::<AbsolutePath>()?;
    let home = Home::new(&root);
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    std::fs::write(home.state_file(), State::default().to_json()?)?;
    agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())?;
    Ok((directory, home))
}

/// Replaces `state.json` the way the daemon does: a temporary file renamed over it.
async fn save_state(home: &Home) -> Result<(), Box<dyn Error>> {
    let temporary = home.root().join("state.json.tmp");
    tokio::fs::write(&temporary, State::default().to_json()?).await?;
    tokio::fs::rename(&temporary, home.state_file()).await?;
    Ok(())
}

/// Reads the body chunks of `response` until `needle` has appeared `count` times or `within` has passed; returns
/// whether it did.
async fn sees(
    response: &mut reqwest::Response,
    needle: &str,
    count: usize,
    within: Duration,
) -> Result<bool, Box<dyn Error>> {
    let mut text = String::new();
    let read = async {
        while let Some(chunk) = response.chunk().await? {
            text.push_str(&String::from_utf8_lossy(&chunk));
            if text.matches(needle).count() >= count {
                return Ok::<bool, reqwest::Error>(true);
            }
        }
        Ok(false)
    };
    Ok(tokio::time::timeout(within, read).await.unwrap_or(Ok(false))?)
}

#[tokio::test]
async fn events_stream_has_the_event_stream_type() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home()?;
    let served = serve(&home).await?;
    let response = reqwest::get(format!("http://{}/events", served.address)).await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-cache");
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_state_sends_a_state_event_within_3_s() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home()?;
    let served = serve(&home).await?;
    let mut response = reqwest::get(format!("http://{}/events", served.address)).await?;
    save_state(&home).await?;
    assert!(sees(&mut response, "event: state\ndata: 1\n", 1, Duration::from_secs(3)).await?);
    Ok(())
}

#[tokio::test]
async fn ticks_come_every_2_s() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home()?;
    let served = serve(&home).await?;
    let mut response = reqwest::get(format!("http://{}/events", served.address)).await?;
    assert!(sees(&mut response, "event: tick\ndata: 1\n", 2, Duration::from_secs(5)).await?);
    Ok(())
}

#[tokio::test]
async fn an_unknown_fragment_is_404() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home()?;
    let served = serve(&home).await?;
    let response = reqwest::get(format!("http://{}/fragment/not-a-fragment", served.address)).await?;
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    let text = response.text().await?;
    assert!(text.contains("id=\"dashboard\""));
    assert!(text.contains("This page comes in a later item"));
    Ok(())
}

#[tokio::test]
async fn two_clients_both_get_the_state_event() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home()?;
    let served = serve(&home).await?;
    let mut first = reqwest::get(format!("http://{}/events", served.address)).await?;
    let mut second = reqwest::get(format!("http://{}/events", served.address)).await?;
    save_state(&home).await?;
    assert!(sees(&mut first, "event: state\ndata: 1\n", 1, Duration::from_secs(3)).await?);
    assert!(sees(&mut second, "event: state\ndata: 1\n", 1, Duration::from_secs(3)).await?);
    Ok(())
}

#[tokio::test]
async fn the_layout_connects_to_the_events() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home()?;
    let served = serve(&home).await?;
    let text = reqwest::get(format!("http://{}/", served.address))
        .await?
        .text()
        .await?;
    assert!(text.contains("hx-ext=\"sse\""));
    assert!(text.contains("sse-connect=\"/events\""));
    assert!(text.contains("id=\"live\""));
    Ok(())
}

#[tokio::test]
async fn a_dashboard_whose_watcher_cannot_start_still_sends_ticks() -> Result<(), Box<dyn Error>> {
    let (directory, _home) = home()?;
    let missing = directory
        .path()
        .join("missing")
        .to_str()
        .ok_or("non-UTF-8 temp path")?
        .parse::<AbsolutePath>()?;
    let served = serve(&Home::new(&missing)).await?;
    let mut response = reqwest::get(format!("http://{}/events", served.address)).await?;
    assert!(sees(&mut response, "event: tick\ndata: 1\n", 1, Duration::from_secs(5)).await?);
    Ok(())
}
