//! The `/supervisor` page: the whole room in the layout, the menu link to it, the live reload of its
//! list, and the two wordings for a room that cannot be read or is not configured.

use agent_core::config::AbsolutePath;
use agent_core::config::Config;
use agent_core::decide::turn::Turn;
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
    let _daemon = bind_daemon(&home)?;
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
    // Two historical turn entries whose texts differ: the open turn comes from the state's turn,
    // not from the newest of them.
    let entries = [
        entry("M-3", RoomKind::Turn, RoomAuthor::Daemon, "Rex passes the word")?,
        entry(
            "M-4",
            RoomKind::Message,
            RoomAuthor::Supervisor("rex".parse()?),
            "My answer",
        )?,
        entry("M-9", RoomKind::Turn, RoomAuthor::Daemon, "Rex keeps the word")?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;
    {
        let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
        let config = Config::from_toml_str(
            "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[supervisors.rex]\ncli = 'claude'\n",
        )?;
        let download = Turn::open(&config, "M-10".parse()?, None).ok_or("no supervisor for the turn")?;
        state.set_room_turn(Some(download));
        std::fs::write(home.state_file(), state.to_json()?)?;
    }
    let (_status, html) = body(&home, "/supervisor").await?;
    // Only the open-turn block, up to its first end, not the room entries behind it.
    let turn = html
        .split_once("id=\"supervisor-turn\"")
        .expect("the open turn block")
        .1;
    let block = turn.split_once("</div>").expect("the block's end").0;
    assert!(block.contains("rex answers"), "{block}");
    assert!(block.contains("data-id=\"M-10\""), "{block}");
    assert!(block.contains(">queued<"), "{block}");
    assert!(!block.contains("Rex passes the word"), "{block}");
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
    let _daemon = bind_daemon(&home)?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("No supervisor is configured"), "{html}");
    assert!(!html.contains("<form"), "{html}");
    Ok(())
}

#[tokio::test]
async fn with_the_daemon_down_the_page_says_so() -> Result<(), Box<dyn std::error::Error>> {
    // An intact state and no telling socket: the outage name comes from the connect, not from the
    // state's readability.
    let entries = [entry(
        "M-6",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "Anyone awake?",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(
        html.contains("The daemon does not answer: the room cannot be read or written now"),
        "{html}"
    );
    // The outage lives inside the live block, so the page recovers when the daemon comes back.
    assert!(html.contains("hx-get=\"/fragment/supervisor-room\""), "{html}");
    assert!(
        !html.contains("data-author=\"human\""),
        "the room is not shown during the outage: {html}"
    );
    Ok(())
}

/// Binds a daemon socket that accepts but answers nothing: the probe of the page connects to it and sees a
/// running daemon.
fn bind_daemon(home: &Home) -> Result<tokio::net::UnixListener, std::io::Error> {
    tokio::net::UnixListener::bind(home.socket_file())
}

#[tokio::test]
async fn an_unreadable_state_with_the_daemon_up_is_reported_with_its_reason() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, home) = home_with(&[], true)?;
    std::fs::write(home.state_file(), "not a state")?;
    let _daemon = bind_daemon(&home)?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::SERVICE_UNAVAILABLE, "{html}");
    // The outage wording is the stopped daemon's, not a bad state's.
    assert!(
        !html.contains("The daemon does not answer: the room cannot be read or written now"),
        "{html}"
    );
    Ok(())
}

#[tokio::test]
async fn a_failing_fragment_answers_503_and_keeps_the_page_reloading() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(
        &[entry(
            "M-6",
            RoomKind::Message,
            RoomAuthor::Human { login: None },
            "Still there?",
        )?],
        true,
    )?;
    std::fs::write(home.state_file(), "not a state")?;
    let _daemon = bind_daemon(&home)?;
    let (status, html) = body(&home, "/fragment/supervisor-room").await?;
    assert_eq!(status, reqwest::StatusCode::SERVICE_UNAVAILABLE);
    assert!(html.is_empty(), "{html}");
    Ok(())
}

#[tokio::test]
async fn a_fragment_keeps_the_live_block_when_the_daemon_is_down() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(&[], true)?;
    let (status, html) = body(&home, "/fragment/supervisor-room").await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{html}");
    assert!(html.contains("The daemon does not answer"), "{html}");
    // The block still reloads itself, so the page recovers when the daemon comes back.
    assert!(html.contains("hx-get=\"/fragment/supervisor-room\""), "{html}");
    Ok(())
}

#[tokio::test]
async fn a_page_opened_during_an_outage_gains_the_form_after_recovery() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-9",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "Anyone there?",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    // The daemon is down: the outage page, but the form already on it, inside the live block.
    let (status, page) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{page}");
    assert!(page.contains("The daemon does not answer"), "{page}");
    assert!(
        page.contains("hx-post=\"/supervisor/say\""),
        "the outage page carries the form: {page}"
    );
    // The daemon comes back: the fragment the block reloads carries the form, so a page that was
    // opened during the outage gains it.
    let _daemon = bind_daemon(&home)?;
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert!(
        fragment.contains("hx-post=\"/supervisor/say\""),
        "the recovered fragment carries the form: {fragment}"
    );
    assert!(
        fragment.contains("hx-preserve=\"true\""),
        "the form's draft survives the reload: {fragment}"
    );
    Ok(())
}

#[tokio::test]
async fn the_recovered_fragment_says_when_no_supervisor_is_configured() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(
        &[entry(
            "M-11",
            RoomKind::Message,
            RoomAuthor::Human { login: None },
            "Anyone?",
        )?],
        false,
    )?;
    // The page at first cannot reach the daemon: the outage wording, not the no-supervisors one.
    let (_status, page) = body(&home, "/supervisor").await?;
    assert!(page.contains("The daemon does not answer"), "{page}");
    // The daemon comes back and the live block re-renders: it must carry the no-supervisors wording
    // now, not the outage of the first answer.
    let _daemon = bind_daemon(&home)?;
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert!(fragment.contains("No supervisor is configured."), "{fragment}");
    assert!(!fragment.contains("The daemon does not answer"), "{fragment}");
    Ok(())
}

#[tokio::test]
async fn a_historical_turn_is_not_the_open_turn() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry("M-7", RoomKind::Turn, RoomAuthor::Daemon, "Rex answers")?,
        entry("M-8", RoomKind::Turn, RoomAuthor::Daemon, "Rex passed")?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;
    let (_status, html) = body(&home, "/supervisor").await?;
    // The room is on the page, so the negative name is answered within the room: the finished turn
    // entries are shown there, but none of them is the open turn.
    assert!(html.contains("Rex passed"), "{html}");
    assert!(!html.contains("id=\"supervisor-turn\""), "{html}");
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert!(fragment.contains("Rex passed"), "{fragment}");
    assert!(!fragment.contains("id=\"supervisor-turn\""), "{fragment}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_carries_the_form_once() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-2",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "hello",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _keep = bind_daemon(&home)?;
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert_eq!(
        fragment.matches("id=\"supervisor-say-form\"").count(),
        1,
        "one form slot in the swapped content: {fragment}"
    );
    Ok(())
}

#[tokio::test]
async fn the_page_has_the_write_form_when_supervisors_are_configured() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-1",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "hello",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _keep = bind_daemon(&home)?;
    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{html}");
    // The form is an htmx post that swaps itself, and the live fragment carries it: a page loaded
    // during an outage keeps it through the recovery. Its harness keeps the form's drafts (finding
    // 3 of the review).
    assert!(
        html.contains("hx-post=\"/supervisor/say\""),
        "the form posts to the guarded route with htmx: {html}"
    );
    assert!(
        html.contains("hx-swap=\"outerHTML\""),
        "the response replaces the form: {html}"
    );
    assert!(
        html.contains("id=\"supervisor-say-form\" hx-preserve=\"true\""),
        "the form's draft survives the live reload: {html}"
    );
    assert!(html.contains("name=\"text\""), "the message field: {html}");
    let select = html.split("name=\"to\"").nth(1).expect("the recipient field");
    assert!(
        select.contains("value=\"rex\""),
        "the configured supervisor is offered: {html}"
    );
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert!(
        fragment.contains("hx-post=\"/supervisor/say\""),
        "the fragment carries the form, so a page opened during an outage gains it: {fragment}"
    );
    Ok(())
}

/// The `.from` span of the room entry whose text holds `text` in `html`.
fn author_of<'a>(html: &'a str, text: &str) -> &'a str {
    let entry = html
        .split("<article class=\"room-entry\"")
        .skip(1)
        .find(|part| part.contains(text))
        .unwrap_or_default();
    entry
        .split_once("<span class=\"from\">")
        .and_then(|(_, rest)| rest.split_once("</span>"))
        .map_or("", |(from, _)| from)
}

#[tokio::test]
async fn a_supervisor_entry_names_its_cli_and_model() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-1",
        RoomKind::Message,
        RoomAuthor::Supervisor("rex".parse()?),
        "Supervisor here",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    std::fs::write(
        home.root().join("agents.toml"),
        "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[supervisors.rex]\ncli = 'claude'\nmodel = 'opus'\n",
    )?;
    let _daemon = bind_daemon(&home)?;
    let (_status, html) = body(&home, "/supervisor").await?;
    assert_eq!(
        author_of(&html, "Supervisor here"),
        "supervisor rex (claude opus)",
        "{html}"
    );
    let (_status, fragment) = body(&home, "/fragment/supervisor-room").await?;
    assert_eq!(
        author_of(&fragment, "Supervisor here"),
        "supervisor rex (claude opus)",
        "{fragment}"
    );
    Ok(())
}

#[tokio::test]
async fn a_supervisor_missing_from_the_config_is_named_alone() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-1",
        RoomKind::Message,
        RoomAuthor::Supervisor("rex".parse()?),
        "An old word",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;
    let (_status, html) = body(&home, "/supervisor").await?;
    assert_eq!(author_of(&html, "An old word"), "supervisor rex", "{html}");
    Ok(())
}

#[tokio::test]
async fn supervisor_entries_are_highlighted() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(&[], true)?;
    let (status, css) = body(&home, "/static/app.css").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(css.contains(".room-entry[data-author^=\"supervisor:\"]"), "{css}");
    Ok(())
}
