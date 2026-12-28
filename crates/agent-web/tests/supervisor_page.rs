//! The `/supervisor` page: the whole room in the layout, the menu link to it, the live reload of its
//! list, and the two wordings for a room that cannot be read or is not configured.

use agent_core::config::AbsolutePath;
use agent_core::ids::SupervisorName;
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind, State};
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

/// The same HTTP request path is used by the page and htmx.
async fn body(home: &Home, path: &str) -> Result<(reqwest::StatusCode, String), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let router = router_with_home(home.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let text = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, text))
}

/// A home whose state carries `entries`; `configured` decides whether the supervisors directory exists.
fn home_with(entries: &[RoomEntry], configured: bool) -> Result<(tempfile::TempDir, Home), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    let mut state = State::new();
    for entry in entries {
        state.record_room(entry.clone(), 200.try_into()?);
    }
    std::fs::write(home.state_file(), state.to_json()?)?;
    if configured {
        let open: SupervisorName = "rex".parse()?;
        std::fs::create_dir_all(home.root().join("supervisors").join(open.as_str()))?;
    }
    Ok((directory, home))
}

fn entry(id: &str, kind: RoomKind, from: RoomAuthor, text: &str) -> Result<RoomEntry, Box<dyn std::error::Error>> {
    Ok(RoomEntry {
        id: id.parse()?,
        at: "2026-12-28T12:00:00Z".parse()?,
        from,
        kind,
        text: text.to_owned().try_into()?,
        to: None,
        reply_to: None,
    })
}

#[tokio::test]
async fn the_supervisor_page_lists_the_room() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry(
            "M-1",
            RoomKind::Message,
            RoomAuthor::Human { login: None },
            "Hello **supervisors**",
        )?,
        entry(
            "M-2",
            RoomKind::Message,
            RoomAuthor::Supervisor("rex".parse()?),
            "The room <b>is</b> safe",
        )?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    // The menu links to the page.
    assert!(html.contains("href=\"/supervisor\""), "{html}");
    assert!(html.contains("<h1>Supervisor</h1>"), "{html}");
    // The text is rendered with the item 3.1 renderer: bold as markup, HTML escaped.
    assert!(html.contains("<strong>supervisors</strong>"), "{html}");
    assert!(html.contains("&lt;b&gt;"), "{html}");
    assert!(html.contains("data-author=\"human\""), "{html}");
    assert!(html.contains("data-author=\"supervisor:rex\""), "{html}");
    // The list reloads itself like the other live blocks of the dashboard.
    assert!(html.contains("hx-get=\"/fragment/supervisor-room\""), "{html}");
    // The fragment answers alone, with the same list.
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert!(fragment.contains("<strong>supervisors</strong>"), "{fragment}");
    Ok(())
}

#[tokio::test]
async fn the_page_shows_whose_part_it_is() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry("M-3", RoomKind::Turn, RoomAuthor::Daemon, "Rex answers")?,
        entry(
            "M-4",
            RoomKind::Message,
            RoomAuthor::Supervisor("rex".parse()?),
            "My answer",
        )?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let (_status, html) = body(&home, "/supervisor").await?;
    assert!(html.contains("id=\"supervisor-turn\""), "{html}");
    let turn = html.split_once("id=\"supervisor-turn\"").map_or("", |suf| suf.1);
    assert!(turn.contains("Rex answers"), "{turn}");
    Ok(())
}

#[tokio::test]
async fn without_supervisors_the_page_says_so() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-5",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "Anyone?",
    )?];
    let (_directory, home) = home_with(&entries, false)?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("No supervisor is configured"), "{html}");
    assert!(!html.contains("<form"), "{html}");
    Ok(())
}

#[tokio::test]
async fn with_the_daemon_down_the_page_says_so() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(&[], true)?;
    std::fs::write(home.state_file(), "not a state")?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(
        html.contains("The daemon does not answer: the room cannot be read or written now"),
        "{html}"
    );
    Ok(())
}
