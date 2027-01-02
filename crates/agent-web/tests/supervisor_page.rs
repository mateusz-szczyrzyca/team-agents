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
    // The owner (30.12): no recipient choice; the form names who every post reaches.
    assert!(
        html.contains("<p class=\"to\">To: all supervisors (rex)</p>"),
        "the configured supervisor is named as a recipient: {html}"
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

/// The state of the team pages: a question of task `193002` answered (asked 19:36), one of task `193011` open (asked
/// 19:48), both teams open.
const TEAMS: &str = include_str!("fixtures/state-teams.json");

/// The task whose question is answered in [`TEAMS`].
const ANSWERED_TASK: &str = "task-20261111-193002-k3x9";

/// The task whose question is open in [`TEAMS`].
const OPEN_TASK: &str = "task-20261111-193011-k3x9";

/// A home with the teams of [`TEAMS`], their questions files `answered` and `open`, the room `entries`, supervisors
/// configured and a daemon that accepts.
fn home_with_questions(
    answered: &str,
    open: &str,
    entries: &[RoomEntry],
) -> Result<(tempfile::TempDir, Home, tokio::net::UnixListener), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().to_str().ok_or("non-UTF-8 temp path")?;
    let home = Home::new(&root.parse::<AbsolutePath>()?);
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    let mut state = State::from_json(&TEAMS.replace("/home/dev/agents-test", root))?;
    for entry in entries {
        state.record_room(entry.clone(), 200.try_into()?);
    }
    std::fs::write(home.state_file(), state.to_json()?)?;
    for (task, text) in [(ANSWERED_TASK, answered), (OPEN_TASK, open)] {
        let dir = home.root().join("tasks").join(task);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("questions-1.md"), text)?;
    }
    std::fs::create_dir_all(home.root().join("supervisors").join("rex"))?;
    let daemon = bind_daemon(&home)?;
    Ok((directory, home, daemon))
}

/// The room entry at `at` with `kind`, `from` and `text`.
fn entry_at(
    id: &str,
    at: &str,
    kind: RoomKind,
    from: RoomAuthor,
    text: &str,
) -> Result<RoomEntry, Box<dyn std::error::Error>> {
    Ok(RoomEntry {
        at: at.parse()?,
        ..entry(id, kind, from, text)?
    })
}

/// The element of `html` that starts at the last `<details` before `marker`, up to its `</details>`.
fn details_with<'a>(html: &'a str, marker: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    let at = html
        .find(marker)
        .ok_or_else(|| format!("{marker} is not on the page: {html}"))?;
    let before = html.get(..at).ok_or("the marker is not on a character boundary")?;
    let start = before.rfind("<details").ok_or("no entry starts before the marker")?;
    let from = html.get(start..).ok_or("the entry is not on a character boundary")?;
    let end = from.find("</details>").ok_or("the entry does not end")?;
    Ok(from.get(..end).ok_or("the end is not on a character boundary")?)
}

#[tokio::test]
async fn an_open_question_is_a_folded_entry_with_its_title() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home, _daemon) = home_with_questions(
        "## 1. Done?\n\n**ANSWERED**\n",
        "## 1. Split <b>now</b>?\n\nBecause.\n\n## 2. And then?\n",
        &[],
    )?;

    let (_status, html) = body(&home, "/supervisor").await?;

    let open = details_with(&html, OPEN_TASK)?;
    assert!(
        open.starts_with("<details class=\"room-entry room-question\""),
        "{open}"
    );
    assert!(open.contains("data-state=\"open\""), "{open}");
    assert!(open.contains("Split &lt;b&gt;now&lt;/b&gt;? (+1 more)"), "{open}");
    let (_summary, folded) = open.split_once("</summary>").ok_or("no summary")?;
    assert!(
        folded.contains("Because."),
        "the whole file is behind the arrow: {open}"
    );
    Ok(())
}

#[tokio::test]
async fn an_answered_question_shows_its_verdict_behind_the_arrow() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home, _daemon) = home_with_questions(
        "## 1. Done?\n\n**Verdict:** a) Yes, merge it.\n\n**ANSWERED**\n",
        "## 1. Split?\n",
        &[],
    )?;

    let (_status, html) = body(&home, "/supervisor").await?;

    let answered = details_with(&html, ANSWERED_TASK)?;
    assert!(answered.contains("data-state=\"answered\""), "{answered}");
    let (_summary, folded) = answered.split_once("</summary>").ok_or("no summary")?;
    assert!(folded.contains("Yes, merge it."), "{answered}");
    Ok(())
}

#[tokio::test]
async fn only_the_questions_file_the_state_names_is_shown() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home, _daemon) = home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &[])?;
    let records = home.root().join("records").join(OPEN_TASK);
    std::fs::create_dir_all(&records)?;
    std::fs::write(records.join("questions-1.published.md"), "## 1. The published copy?\n")?;
    std::fs::write(
        records.join("questions-2.md"),
        "## 1. A file the state does not name?\n",
    )?;

    let (_status, html) = body(&home, "/supervisor").await?;

    assert!(!html.contains("The published copy"), "{html}");
    assert!(!html.contains("A file the state does not name"), "{html}");
    assert_eq!(html.matches("data-kind=\"question\"").count(), 2, "{html}");
    Ok(())
}

#[tokio::test]
async fn questions_take_their_place_among_the_messages_by_time() -> Result<(), Box<dyn std::error::Error>> {
    let message = entry_at(
        "M-1",
        "2026-11-11T19:40:00Z",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "Between the two questions",
    )?;
    let (_directory, home, _daemon) =
        home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &[message])?;

    let (_status, html) = body(&home, "/supervisor").await?;

    let answered = html.find(ANSWERED_TASK).ok_or("no answered question")?;
    let between = html.find("Between the two questions").ok_or("no message")?;
    let open = html.find(OPEN_TASK).ok_or("no open question")?;
    assert!(answered < between && between < open, "{html}");
    Ok(())
}

#[tokio::test]
async fn a_supervisors_answer_shows_the_question_and_its_verdict() -> Result<(), Box<dyn std::error::Error>> {
    let action = entry_at(
        "M-2",
        "2026-11-11T19:45:00Z",
        RoomKind::Action,
        RoomAuthor::Daemon,
        &format!("supervisor:rex answer {ANSWERED_TASK} questions-1: accepted"),
    )?;
    let (_directory, home, _daemon) = home_with_questions(
        "## 1. Done?\n\n**Verdict:** a) Yes, merge it.\n\n**ANSWERED**\n",
        "## 1. Split?\n",
        &[action],
    )?;

    let (_status, html) = body(&home, "/supervisor").await?;

    let answer = details_with(&html, "answered question 1 of")?;
    let (summary, folded) = answer.split_once("</summary>").ok_or("no summary")?;
    assert!(summary.contains("supervisor rex"), "{answer}");
    assert!(summary.contains(": Done?"), "{answer}");
    assert!(summary.contains("accepted"), "{answer}");
    assert!(folded.contains("Yes, merge it."), "{answer}");
    let question = details_with(
        &html,
        "class=\"room-entry room-question\" data-kind=\"question\" data-state=\"answered\"",
    )?;
    assert!(question.contains(" by supervisor rex"), "{question}");
    Ok(())
}

#[tokio::test]
async fn an_action_that_is_not_an_answer_is_shown_as_before() -> Result<(), Box<dyn std::error::Error>> {
    let action = entry_at(
        "M-2",
        "2026-11-11T19:45:00Z",
        RoomKind::Action,
        RoomAuthor::Daemon,
        "supervisor:rex room post: accepted",
    )?;
    let (_directory, home, _daemon) =
        home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &[action])?;

    let (_status, html) = body(&home, "/supervisor").await?;

    assert!(
        html.contains("<article class=\"room-entry\" data-kind=\"action\""),
        "{html}"
    );
    assert!(html.contains("supervisor:rex room post: accepted"), "{html}");
    Ok(())
}

/// The owner (30.12): "it should be always all supervisors, no separate option" — the form names no
/// recipient, so every configured supervisor receives the post.
#[tokio::test]
async fn the_write_form_offers_no_recipient_choice() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-1",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "hello",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _keep = bind_daemon(&home)?;
    let (_status, html) = body(&home, "/supervisor").await?;
    assert!(
        html.contains("hx-post=\"/supervisor/say\""),
        "the form is there: {html}"
    );
    assert!(!html.contains("name=\"to\""), "no recipient field: {html}");
    assert!(!html.contains("<select"), "no recipient choice: {html}");
    Ok(())
}

/// A supervisor's multi-line Markdown post keeps its lines, lists and bold on the page.
#[tokio::test]
async fn a_supervisors_markdown_post_keeps_its_formatting() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-1",
        RoomKind::Message,
        RoomAuthor::Supervisor("rex".parse()?),
        "State at 13:30:\n\n1. **2c7i** gating\n2. ia5c running\n\n- no questions\n- no stall",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _keep = bind_daemon(&home)?;
    let (_status, html) = body(&home, "/supervisor").await?;
    assert!(html.contains("<p>State at 13:30:</p>"), "{html}");
    assert!(
        html.contains("<ol><li><strong>2c7i</strong> gating</li><li>ia5c running</li></ol>"),
        "{html}"
    );
    assert!(
        html.contains("<ul><li>no questions</li><li>no stall</li></ul>"),
        "{html}"
    );
    Ok(())
}

/// Fetches `path` and returns its status, headers and body so incremental and whole-room headers are checked too.
async fn response_with_headers(
    home: &Home,
    path: &str,
) -> Result<(reqwest::StatusCode, reqwest::header::HeaderMap, String), Box<dyn std::error::Error>> {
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
    let headers = response.headers().clone();
    let text = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, headers, text))
}

#[tokio::test]
async fn the_fragment_after_an_id_holds_only_newer_entries() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry("M-1", RoomKind::Message, RoomAuthor::Human { login: None }, "First")?,
        entry("M-2", RoomKind::Message, RoomAuthor::Human { login: None }, "Second")?,
        entry("M-3", RoomKind::Message, RoomAuthor::Human { login: None }, "Third")?,
        entry("M-4", RoomKind::Message, RoomAuthor::Human { login: None }, "Fourth")?,
        entry("M-5", RoomKind::Message, RoomAuthor::Human { login: None }, "Fifth")?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, fragment) = body(&home, "/fragment/supervisor-room?after=M-3").await?;

    assert_eq!(status, reqwest::StatusCode::OK, "{fragment}");
    assert!(!fragment.contains("First"), "{fragment}");
    assert!(!fragment.contains("Second"), "{fragment}");
    assert!(!fragment.contains("Third"), "{fragment}");
    assert!(!fragment.contains("id=\"supervisor-room\""), "{fragment}");
    assert!(!fragment.contains("id=\"supervisor-say-form\""), "{fragment}");
    let pos4 = fragment.find("data-id=\"M-4\"").ok_or("M-4 missing")?;
    let pos5 = fragment.find("data-id=\"M-5\"").ok_or("M-5 missing")?;
    assert!(pos4 < pos5, "M-4 must precede M-5: {fragment}");
    assert!(fragment.contains("Fourth"), "{fragment}");
    assert!(fragment.contains("Fifth"), "{fragment}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_after_the_newest_id_is_empty() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry("M-1", RoomKind::Message, RoomAuthor::Human { login: None }, "First")?,
        entry("M-2", RoomKind::Message, RoomAuthor::Human { login: None }, "Second")?,
        entry("M-3", RoomKind::Message, RoomAuthor::Human { login: None }, "Third")?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, fragment) = body(&home, "/fragment/supervisor-room?after=M-3").await?;

    assert_eq!(status, reqwest::StatusCode::NO_CONTENT, "{fragment}");
    assert!(fragment.is_empty(), "{fragment}");
    Ok(())
}

#[tokio::test]
async fn an_after_id_no_longer_kept_gives_the_whole_room() -> Result<(), Box<dyn std::error::Error>> {
    // M-0 cannot be parsed as a positive RoomId while the room starts at M-1.
    let entries = [
        entry("M-1", RoomKind::Message, RoomAuthor::Human { login: None }, "First")?,
        entry("M-2", RoomKind::Message, RoomAuthor::Human { login: None }, "Second")?,
        entry("M-3", RoomKind::Message, RoomAuthor::Human { login: None }, "Third")?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, headers, fragment) = response_with_headers(&home, "/fragment/supervisor-room?after=M-0").await?;

    assert_eq!(status, reqwest::StatusCode::OK, "{fragment}");
    assert_eq!(
        headers.get("hx-retarget").and_then(|value| value.to_str().ok()),
        Some("#supervisor-room")
    );
    assert_eq!(
        headers.get("hx-reswap").and_then(|value| value.to_str().ok()),
        Some("outerHTML")
    );
    assert!(fragment.contains("<section id=\"supervisor-room\""), "{fragment}");
    assert!(fragment.contains("data-newest=\"M-3\""), "{fragment}");
    assert!(fragment.contains("data-id=\"M-1\""), "{fragment}");
    assert!(fragment.contains("data-id=\"M-2\""), "{fragment}");
    assert!(fragment.contains("data-id=\"M-3\""), "{fragment}");
    assert!(fragment.contains("hx-swap=\"beforeend\""), "{fragment}");

    // A valid id dropped by room_keep (M-1 missing when room starts at M-2) also resyncs the whole room.
    let trimmed = [
        entry("M-2", RoomKind::Message, RoomAuthor::Human { login: None }, "Second")?,
        entry("M-3", RoomKind::Message, RoomAuthor::Human { login: None }, "Third")?,
        entry("M-4", RoomKind::Message, RoomAuthor::Human { login: None }, "Fourth")?,
    ];
    let (_dir2, home2) = home_with(&trimmed, true)?;
    let _daemon2 = bind_daemon(&home2)?;

    let (status2, headers2, fragment2) = response_with_headers(&home2, "/fragment/supervisor-room?after=M-1").await?;
    assert_eq!(status2, reqwest::StatusCode::OK, "{fragment2}");
    assert_eq!(
        headers2.get("hx-retarget").and_then(|value| value.to_str().ok()),
        Some("#supervisor-room")
    );
    assert_eq!(
        headers2.get("hx-reswap").and_then(|value| value.to_str().ok()),
        Some("outerHTML")
    );
    assert!(fragment2.contains("data-newest=\"M-4\""), "{fragment2}");
    assert!(fragment2.contains("data-id=\"M-2\""), "{fragment2}");
    assert!(fragment2.contains("data-id=\"M-4\""), "{fragment2}");

    // An unparseable non-numeric cursor also resyncs the whole room.
    let (status3, headers3, fragment3) =
        response_with_headers(&home2, "/fragment/supervisor-room?after=not-an-id").await?;
    assert_eq!(status3, reqwest::StatusCode::OK, "{fragment3}");
    assert_eq!(
        headers3.get("hx-reswap").and_then(|value| value.to_str().ok()),
        Some("outerHTML")
    );
    assert!(fragment3.contains("<section id=\"supervisor-room\""), "{fragment3}");
    Ok(())
}

#[tokio::test]
async fn the_room_block_reloads_on_state_changes_only() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry("M-1", RoomKind::Message, RoomAuthor::Human { login: None }, "First")?,
        entry("M-2", RoomKind::Message, RoomAuthor::Human { login: None }, "Second")?,
        entry("M-3", RoomKind::Message, RoomAuthor::Human { login: None }, "Third")?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, html) = body(&home, "/supervisor").await?;

    assert_eq!(status, reqwest::StatusCode::OK, "{html}");
    let start = html.find("<section id=\"supervisor-room\"").ok_or("no room section")?;
    let rest = html.get(start..).ok_or("bad slice")?;
    let tag_end = rest.find('>').ok_or("unclosed section tag")?;
    let open_tag = rest.get(..=tag_end).ok_or("bad tag slice")?;
    assert!(open_tag.contains("hx-trigger=\"sse:state\""), "{open_tag}");
    assert!(!open_tag.contains("sse:tick"), "{open_tag}");
    assert!(open_tag.contains("data-newest=\"M-3\""), "{open_tag}");
    assert!(open_tag.contains("hx-swap=\"beforeend\""), "{open_tag}");
    assert!(open_tag.contains("hx-target=\"#supervisor-room .room\""), "{open_tag}");
    assert!(open_tag.contains("hx-disinherit=\"hx-target hx-swap\""), "{open_tag}");
    assert!(html.contains("data-id=\"M-1\""), "{html}");
    assert!(html.contains("data-id=\"M-2\""), "{html}");
    assert!(html.contains("data-id=\"M-3\""), "{html}");
    Ok(())
}

#[tokio::test]
async fn the_open_turn_block_reloads_independently_on_state_changes() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry(
        "M-1",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "First",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;
    {
        let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
        let config = Config::from_toml_str(
            "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[supervisors.rex]\ncli = 'claude'\n",
        )?;
        let turn = Turn::open(&config, "M-2".parse()?, None).ok_or("no supervisor for the turn")?;
        state.set_room_turn(Some(turn));
        std::fs::write(home.state_file(), state.to_json()?)?;
    }

    let (_status, page) = body(&home, "/supervisor").await?;
    assert!(page.contains("id=\"supervisor-turn-box\""), "{page}");
    assert!(page.contains("hx-get=\"/fragment/supervisor-turn\""), "{page}");

    let (status, turn_fragment) = body(&home, "/fragment/supervisor-turn").await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{turn_fragment}");
    assert!(turn_fragment.contains("id=\"supervisor-turn-box\""), "{turn_fragment}");
    assert!(turn_fragment.contains("hx-trigger=\"sse:state\""), "{turn_fragment}");
    assert!(!turn_fragment.contains("sse:tick"), "{turn_fragment}");
    assert!(turn_fragment.contains("hx-target=\"this\""), "{turn_fragment}");
    assert!(turn_fragment.contains("hx-swap=\"outerHTML\""), "{turn_fragment}");
    assert!(turn_fragment.contains("id=\"supervisor-turn\""), "{turn_fragment}");
    assert!(turn_fragment.contains("rex answers"), "{turn_fragment}");
    assert!(!turn_fragment.contains("First"), "{turn_fragment}");
    assert!(!turn_fragment.contains("id=\"supervisor-say-form\""), "{turn_fragment}");

    // When the turn closes, the fragment stays mounted as an empty box without #supervisor-turn.
    {
        let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
        state.set_room_turn(None);
        std::fs::write(home.state_file(), state.to_json()?)?;
    }
    let (status2, empty_turn) = body(&home, "/fragment/supervisor-turn").await?;
    assert_eq!(status2, reqwest::StatusCode::OK, "{empty_turn}");
    assert!(empty_turn.contains("id=\"supervisor-turn-box\""), "{empty_turn}");
    assert!(
        empty_turn.contains("hx-get=\"/fragment/supervisor-turn\""),
        "{empty_turn}"
    );
    assert!(!empty_turn.contains("id=\"supervisor-turn\""), "{empty_turn}");
    Ok(())
}

#[tokio::test]
async fn an_answer_entry_carries_its_data_id() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry_at(
            "M-1",
            "2026-11-11T19:40:00Z",
            RoomKind::Message,
            RoomAuthor::Human { login: None },
            "Before answer",
        )?,
        entry_at(
            "M-2",
            "2026-11-11T19:45:00Z",
            RoomKind::Action,
            RoomAuthor::Daemon,
            &format!("supervisor:rex answer {ANSWERED_TASK} questions-1: accepted"),
        )?,
    ];
    let (_directory, home, _daemon) = home_with_questions(
        "## 1. Done?\n\n**Verdict:** a) Yes.\n\n**ANSWERED**\n",
        "## 1. Split?\n",
        &entries,
    )?;

    let (_status, html) = body(&home, "/supervisor").await?;
    let answer = details_with(&html, "answered question 1 of")?;
    assert!(answer.contains("data-id=\"M-2\""), "{answer}");

    let (status, fragment) = body(&home, "/fragment/supervisor-room?after=M-1").await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{fragment}");
    assert!(fragment.contains("data-id=\"M-2\""), "{fragment}");
    assert!(fragment.contains("answered question 1 of"), "{fragment}");
    assert!(!fragment.contains("Before answer"), "{fragment}");
    Ok(())
}

#[tokio::test]
async fn app_js_attaches_after_cursor_and_follows_only_room_updates() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(&[], true)?;

    let (status, js) = body(&home, "/static/app.js").await?;

    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(js.contains("htmx:configRequest"), "{js}");
    assert!(js.contains("event.detail.parameters.after"), "{js}");
    assert!(js.contains("data-newest"), "{js}");
    assert!(js.contains("target.id !== 'supervisor-room'"), "{js}");
    assert!(js.contains("event.target !== section"), "{js}");
    Ok(())
}

/// Extracts the `data-questions="..."` attribute value from `html`.
fn data_questions_of(html: &str) -> Result<String, Box<dyn std::error::Error>> {
    let rest = html
        .split_once("data-questions=\"")
        .ok_or_else(|| format!("data-questions missing: {html}"))?
        .1;
    let value = rest.split_once('"').ok_or("unclosed data-questions attribute")?.0;
    Ok(value.to_owned())
}

#[tokio::test]
async fn a_changed_questions_signature_resyncs_the_whole_room() -> Result<(), Box<dyn std::error::Error>> {
    let initial = [entry_at(
        "M-1",
        "2026-11-11T19:40:00Z",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "Initial message",
    )?];
    let (_directory, home, _daemon) = home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &initial)?;

    let (_status, page_before) = body(&home, "/supervisor").await?;
    let old_sig = data_questions_of(&page_before)?;
    assert!(!old_sig.is_empty(), "{page_before}");

    // Answering the open question changes the questions signature; also add a newer room entry M-2.
    let open_path = home.root().join("tasks").join(OPEN_TASK).join("questions-1.md");
    std::fs::write(&open_path, "## 1. Split?\n\n**Verdict:** a) Yes.\n\n**ANSWERED**\n")?;
    {
        let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
        state.record_room(
            entry_at(
                "M-2",
                "2026-11-11T19:50:00Z",
                RoomKind::Message,
                RoomAuthor::Human { login: None },
                "Newer message",
            )?,
            200.try_into()?,
        );
        std::fs::write(home.state_file(), state.to_json()?)?;
    }

    let (_status, page_after) = body(&home, "/supervisor").await?;
    let new_sig = data_questions_of(&page_after)?;
    assert_ne!(old_sig, new_sig, "answering a question must change data-questions");

    // A request carrying the old signature gets the whole room with the question shown as answered.
    let (status_old, headers_old, resync) = response_with_headers(
        &home,
        &format!("/fragment/supervisor-room?after=M-1&questions={old_sig}"),
    )
    .await?;
    assert_eq!(status_old, reqwest::StatusCode::OK, "{resync}");
    assert_eq!(
        headers_old.get("hx-retarget").and_then(|value| value.to_str().ok()),
        Some("#supervisor-room")
    );
    assert_eq!(
        headers_old.get("hx-reswap").and_then(|value| value.to_str().ok()),
        Some("outerHTML")
    );
    assert!(resync.contains("<section id=\"supervisor-room\""), "{resync}");
    assert!(resync.contains(&format!("data-questions=\"{new_sig}\"")), "{resync}");
    let open_now_answered = details_with(&resync, OPEN_TASK)?;
    assert!(
        open_now_answered.contains("data-state=\"answered\""),
        "{open_now_answered}"
    );

    // A request carrying the current signature gets only the newer entry M-2.
    let (status_cur, delta) = body(
        &home,
        &format!("/fragment/supervisor-room?after=M-1&questions={new_sig}"),
    )
    .await?;
    assert_eq!(status_cur, reqwest::StatusCode::OK, "{delta}");
    assert!(delta.contains("data-id=\"M-2\""), "{delta}");
    assert!(delta.contains("Newer message"), "{delta}");
    assert!(!delta.contains("Initial message"), "{delta}");
    assert!(!delta.contains("id=\"supervisor-room\""), "{delta}");

    // app.js sends the questions signature alongside after.
    let (_js_status, js) = body(&home, "/static/app.js").await?;
    assert!(js.contains("data-questions"), "{js}");
    assert!(js.contains("event.detail.parameters.questions"), "{js}");
    Ok(())
}

#[tokio::test]
async fn the_outage_block_keeps_tick_reload_for_recovery() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with(&[], true)?;

    let (page_status, page) = body(&home, "/supervisor").await?;
    assert_eq!(page_status, reqwest::StatusCode::OK);
    assert!(page.contains("hx-trigger=\"sse:state, sse:tick\""), "{page}");

    let (frag_status, frag) = body(&home, "/fragment/supervisor-room").await?;
    assert_eq!(frag_status, reqwest::StatusCode::OK);
    assert!(frag.contains("hx-trigger=\"sse:state, sse:tick\""), "{frag}");
    Ok(())
}

#[tokio::test]
async fn an_empty_room_with_matching_questions_signature_returns_no_content() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, home, _daemon) = home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &[])?;

    let (_status, page) = body(&home, "/supervisor").await?;
    let sig = data_questions_of(&page)?;

    // Empty room with matching questions signature returns 204 so opened question details stay open.
    let (status, empty) = body(&home, &format!("/fragment/supervisor-room?after=&questions={sig}")).await?;
    assert_eq!(status, reqwest::StatusCode::NO_CONTENT, "{empty}");
    assert!(empty.is_empty(), "{empty}");

    // When a first room entry arrives, the empty-cursor request resyncs the whole room.
    {
        let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
        state.record_room(
            entry_at(
                "M-1",
                "2026-11-11T19:50:00Z",
                RoomKind::Message,
                RoomAuthor::Human { login: None },
                "First entry",
            )?,
            200.try_into()?,
        );
        std::fs::write(home.state_file(), state.to_json()?)?;
    }

    let (status_first, headers_first, resync) =
        response_with_headers(&home, &format!("/fragment/supervisor-room?after=&questions={sig}")).await?;
    assert_eq!(status_first, reqwest::StatusCode::OK, "{resync}");
    assert_eq!(
        headers_first.get("hx-retarget").and_then(|value| value.to_str().ok()),
        Some("#supervisor-room")
    );
    assert_eq!(
        headers_first.get("hx-reswap").and_then(|value| value.to_str().ok()),
        Some("outerHTML")
    );
    assert!(resync.contains("data-newest=\"M-1\""), "{resync}");
    assert!(resync.contains("First entry"), "{resync}");
    Ok(())
}

#[tokio::test]
async fn a_choice_text_with_markup_is_rendered_as_text() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [entry_at(
        "M-1",
        "2026-11-11T19:40:00Z",
        RoomKind::Message,
        RoomAuthor::Supervisor("rex".parse()?),
        "Pick one:\n\nChoose one:\na) <script>x</script>\nb) Keep it",
    )?];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(!html.contains("<script>x</script>"), "{html}");
    assert!(
        html.contains("value=\"a) &lt;script&gt;x&lt;/script&gt;\""),
        "radio value must escape markup: {html}"
    );
    assert!(
        html.contains("<span>a) &lt;script&gt;x&lt;/script&gt;</span>"),
        "radio label must escape markup: {html}"
    );
    Ok(())
}

#[tokio::test]
async fn a_message_with_choices_shows_a_radio_form_posting_reply_to_and_to() -> Result<(), Box<dyn std::error::Error>> {
    let entries = [
        entry_at(
            "M-1",
            "2026-11-11T19:40:00Z",
            RoomKind::Message,
            RoomAuthor::Supervisor("rex".parse()?),
            "Should we merge?\n\nChoose one:\na) Merge now\nb) Wait for gate",
        )?,
        entry_at(
            "M-2",
            "2026-11-11T19:41:00Z",
            RoomKind::Message,
            RoomAuthor::Human { login: None },
            "Choose one:\na) Human option one\nb) Human option two",
        )?,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    let (_, after_m1) = html.split_once("data-id=\"M-1\"").ok_or("M-1 missing")?;
    let (m1, after_m2) = after_m1.split_once("data-id=\"M-2\"").ok_or("M-2 missing")?;
    let (m2, _) = after_m2.split_once("</article>").ok_or("M-2 closing tag missing")?;

    assert!(m1.contains("hx-post=\"/supervisor/say\""), "{m1}");
    assert!(m1.contains("action=\"/supervisor/say\""), "{m1}");
    assert!(m1.contains("name=\"to\" value=\"rex\""), "{m1}");
    assert!(m1.contains("name=\"reply_to\" value=\"M-1\""), "{m1}");
    assert!(m1.contains("name=\"request\" value=\""), "{m1}");
    assert!(
        m1.contains("type=\"radio\" name=\"choice\" value=\"a) Merge now\""),
        "{m1}"
    );
    assert!(
        m1.contains("type=\"radio\" name=\"choice\" value=\"b) Wait for gate\""),
        "{m1}"
    );
    assert!(m1.contains("name=\"note\""), "{m1}");
    assert!(m1.contains(">Send</button>"), "{m1}");

    // Human messages never get choice buttons.
    assert!(!m2.contains("type=\"radio\""), "{m2}");
    Ok(())
}

#[tokio::test]
async fn a_replied_choice_shows_what_was_chosen_and_no_buttons() -> Result<(), Box<dyn std::error::Error>> {
    let mut reply = entry_at(
        "M-2",
        "2026-11-11T19:45:00Z",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "b) Wait for gate\n\nWait until CI is green.",
    )?;
    reply.reply_to = Some("M-1".parse()?);
    let entries = [
        entry_at(
            "M-1",
            "2026-11-11T19:40:00Z",
            RoomKind::Message,
            RoomAuthor::Supervisor("rex".parse()?),
            "Should we merge?\n\nChoose one:\na) Merge now\nb) Wait for gate",
        )?,
        reply,
    ];
    let (_directory, home) = home_with(&entries, true)?;
    let _daemon = bind_daemon(&home)?;

    let (status, html) = body(&home, "/supervisor").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    let (_, after_m1) = html.split_once("data-id=\"M-1\"").ok_or("M-1 missing")?;
    let (m1, _) = after_m1.split_once("data-id=\"M-2\"").ok_or("M-2 missing")?;

    assert!(m1.contains("You chose b) Wait for gate"), "{m1}");
    assert!(!m1.contains("type=\"radio\""), "{m1}");
    assert!(!m1.contains("name=\"choice\""), "{m1}");
    assert!(!m1.contains(">Send</button>"), "{m1}");
    Ok(())
}

#[tokio::test]
async fn an_incremental_fragment_updates_an_answered_choice_without_resyncing_the_room()
-> Result<(), Box<dyn std::error::Error>> {
    let mut reply = entry_at(
        "M-3",
        "2026-11-11T19:45:00Z",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "b) Wait for gate\n\nWait until CI is green.",
    )?;
    reply.reply_to = Some("M-1".parse()?);
    let initial = [
        entry_at(
            "M-1",
            "2026-11-11T19:40:00Z",
            RoomKind::Message,
            RoomAuthor::Supervisor("rex".parse()?),
            "Should we merge?\n\nChoose one:\na) Merge now\nb) Wait for gate",
        )?,
        entry_at(
            "M-2",
            "2026-11-11T19:41:00Z",
            RoomKind::Message,
            RoomAuthor::Human { login: None },
            "Unrelated earlier message",
        )?,
    ];
    let (_directory, home) = home_with(&initial, true)?;
    let _daemon = bind_daemon(&home)?;

    let (page_status, page_html) = body(&home, "/supervisor").await?;
    assert_eq!(page_status, reqwest::StatusCode::OK);
    assert!(
        page_html.contains("id=\"choice-M-1\""),
        "choice form carries a stable slot id for targeted updates: {page_html}"
    );

    {
        let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
        state.record_room(reply, 200.try_into()?);
        std::fs::write(home.state_file(), state.to_json()?)?;
    }

    let (status, headers, fragment) = response_with_headers(&home, "/fragment/supervisor-room?after=M-2").await?;
    assert_eq!(status, reqwest::StatusCode::OK, "{fragment}");
    assert_eq!(
        headers.get("hx-retarget"),
        None,
        "answering an older choice must not trigger a whole-room resync: {fragment}"
    );
    assert_eq!(
        headers.get("hx-reswap"),
        None,
        "answering an older choice must not trigger a whole-room resync: {fragment}"
    );
    assert!(!fragment.contains("id=\"supervisor-room\""), "{fragment}");
    assert!(!fragment.contains("Unrelated earlier message"), "{fragment}");
    assert!(fragment.contains("data-id=\"M-3\""), "{fragment}");
    assert!(fragment.contains("id=\"choice-M-1\""), "{fragment}");
    assert!(fragment.contains("hx-swap-oob=\"outerHTML\""), "{fragment}");
    assert!(fragment.contains("You chose b) Wait for gate"), "{fragment}");
    assert!(!fragment.contains("type=\"radio\""), "{fragment}");
    Ok(())
}

/// The owner (02.01): the daemon's entries in the room ("action · daemon · …", e.g. "proposal P-9 opened by astra:
/// remove") stand out in their own colour, green, apart from the supervisors' yellow.
#[tokio::test]
async fn daemon_entries_are_highlighted_in_green() -> Result<(), Box<dyn std::error::Error>> {
    let action = entry_at(
        "M-2",
        "2026-11-11T19:45:00Z",
        RoomKind::Action,
        RoomAuthor::Daemon,
        "proposal P-9 opened by astra: remove",
    )?;
    let (_directory, home, _daemon) =
        home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &[action])?;

    let (_status, html) = body(&home, "/supervisor").await?;
    let (status, css) = body(&home, "/static/app.css").await?;

    assert!(html.contains("data-kind=\"action\" data-author=\"daemon\""), "{html}");
    assert_eq!(status, reqwest::StatusCode::OK);
    let rule = css
        .split(".room-entry[data-author=\"daemon\"] {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .ok_or("no rule for the daemon's entries in app.css")?;
    assert!(
        rule.contains("#16a34a"),
        "the daemon's entries have a green border: {rule}"
    );
    Ok(())
}

/// The owner (02.01): "my messages should be moved to right side (supervisors + daemon on left side) like in any
/// messenger" — the room is a column, the human's entries sit on its right, everyone else's on its left.
#[tokio::test]
async fn the_humans_entries_sit_on_the_right_of_the_room() -> Result<(), Box<dyn std::error::Error>> {
    let said = entry_at(
        "M-2",
        "2026-11-11T19:45:00Z",
        RoomKind::Message,
        RoomAuthor::Human { login: None },
        "Is the rebuild done?",
    )?;
    let (_directory, home, _daemon) = home_with_questions("## 1. Done?\n\n**ANSWERED**\n", "## 1. Split?\n", &[said])?;

    let (_status, html) = body(&home, "/supervisor").await?;
    let (status, css) = body(&home, "/static/app.css").await?;

    assert!(html.contains("data-kind=\"message\" data-author=\"human\""), "{html}");
    assert_eq!(status, reqwest::StatusCode::OK);
    let rule_of = |selector: &str| {
        css.split(&format!("{selector} {{"))
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .map(str::to_owned)
    };
    let room = rule_of(".room").ok_or("no rule for .room in app.css")?;
    assert!(room.contains("flex-direction: column"), "the room is a column: {room}");
    let human = rule_of(".room-entry[data-author^=\"human\"]").ok_or("no rule for the human's entries in app.css")?;
    assert!(
        human.contains("align-self: flex-end"),
        "the human's entries sit on the right: {human}"
    );
    Ok(())
}
