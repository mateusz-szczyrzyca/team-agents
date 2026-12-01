//! The instances page over HTTP, on this machine's own `/proc`, with a temporary home.

use std::str::FromStr;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// How long a test waits for the size of the home to be measured.
const WAIT: Duration = Duration::from_secs(30);

/// The bytes of the file the tests put in the home.
const FILE_BYTES: usize = 8192;

/// A home holding one file of [`FILE_BYTES`] bytes.
fn home() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("blob"), vec![7u8; FILE_BYTES])?;
    Ok(directory)
}

/// A dashboard on `home` behind a loopback listener; the server stops when the returned guard is dropped.
async fn serve(
    home: &tempfile::TempDir,
) -> Result<(String, tokio::task::JoinHandle<std::io::Result<()>>), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, router_with_home(Home::new(&root))).await });
    Ok((format!("http://{address}"), server))
}

/// The value of the attribute `name` in the first tag of `body` that has `marker`.
fn attribute(body: &str, marker: &str, name: &str) -> Option<String> {
    let tag_start = body.find(marker)?;
    let tag = body.get(tag_start..)?.split('>').next()?;
    let value = tag.split(&format!("{name}=\"")).nth(1)?;
    Some(value.split('"').next()?.to_owned())
}

#[tokio::test]
async fn the_page_shows_this_host_with_its_readings() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (base, server) = serve(&directory).await?;
    let response = reqwest::get(format!("{base}/instances")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await?;
    server.abort();
    for metric in ["uptime", "load", "cpu", "memory", "swap", "home-size"] {
        assert!(body.contains(&format!("data-metric=\"{metric}\"")), "{metric}: {body}");
    }
    assert!(body.contains("data-host=\""), "{body}");
    assert!(body.contains("<table class=\"disks\">"), "{body}");
    assert!(!body.contains("This page comes in a later item"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_cpu_use_is_known_on_the_first_request() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (base, server) = serve(&directory).await?;
    let body = reqwest::get(format!("{base}/instances")).await?.text().await?;
    server.abort();
    let value = attribute(&body, "data-metric=\"cpu\"", "data-value").ok_or("no cpu value")?;
    let tenths: u16 = value.parse()?;
    assert!(tenths <= 1000, "{tenths}");
    Ok(())
}

#[tokio::test]
async fn the_size_of_the_home_is_measured_in_the_background() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (base, server) = serve(&directory).await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    let bytes = loop {
        let body = reqwest::get(format!("{base}/instances")).await?.text().await?;
        if attribute(&body, "data-metric=\"home-size\"", "data-state").as_deref() == Some("measured") {
            break attribute(&body, "data-metric=\"home-size\"", "data-bytes").ok_or("no bytes")?;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the home was not measured: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    server.abort();
    let bytes: usize = bytes.parse()?;
    assert!(bytes >= FILE_BYTES, "{bytes}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_is_the_block_without_the_layout() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (base, server) = serve(&directory).await?;
    let response = reqwest::get(format!("{base}/fragment/instances")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await?;
    server.abort();
    assert!(body.contains("id=\"host-list\""), "{body}");
    assert!(body.contains("hx-trigger=\"sse:tick\""), "{body}");
    assert!(!body.contains("<html"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_page_is_in_the_layout_with_the_menu_entry() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (base, server) = serve(&directory).await?;
    let body = reqwest::get(format!("{base}/instances")).await?.text().await?;
    server.abort();
    assert!(body.contains("data-page=\"/instances\""), "{body}");
    assert_eq!(body.matches("id=\"host-list\"").count(), 1, "{body}");
    Ok(())
}

/// The page of the server at `base` once the size of its home is measured or has failed: the value of the attribute
/// `data-state` and the page.
async fn page_when_measured(base: &str) -> Result<(String, String), Box<dyn std::error::Error>> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let body = reqwest::get(format!("{base}/instances")).await?.text().await?;
        if let Some(state) = attribute(&body, "data-metric=\"home-size\"", "data-state") {
            if state != "measuring" {
                return Ok((state, body));
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the home was not measured: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn the_page_lists_a_real_file_system_with_a_size() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (base, server) = serve(&directory).await?;
    let body = reqwest::get(format!("{base}/instances")).await?.text().await?;
    server.abort();
    let total = attribute(&body, "data-mount=\"", "data-total").ok_or("no file system is listed")?;
    let total: u64 = total.parse()?;
    assert!(total > 0, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_home_that_is_a_symbolic_link_is_measured_as_the_directory_it_names() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = home()?;
    let links = tempfile::tempdir()?;
    let link = links.path().join("home-link");
    std::os::unix::fs::symlink(directory.path(), &link)?;
    let root = AbsolutePath::from_str(link.to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router_with_home(Home::new(&root))).await });
    let (state, body) = page_when_measured(&base).await?;
    server.abort();
    assert_eq!(state, "measured", "{body}");
    let bytes: usize = attribute(&body, "data-metric=\"home-size\"", "data-bytes")
        .ok_or("no bytes")?
        .parse()?;
    assert!(bytes >= FILE_BYTES, "{bytes}");
    Ok(())
}

#[tokio::test]
async fn a_home_that_is_gone_gives_a_page_that_says_it_cannot_be_measured() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let missing = directory.path().join("gone");
    let root = AbsolutePath::from_str(missing.to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router_with_home(Home::new(&root))).await });
    let (state, body) = page_when_measured(&base).await?;
    server.abort();
    assert_eq!(state, "failed", "{body}");
    assert!(body.contains("cannot be measured: "), "{body}");
    Ok(())
}
