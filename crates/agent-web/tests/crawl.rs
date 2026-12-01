//! Crawl public links and check the structure emitted by the HTML builder.

use std::collections::{BTreeSet, VecDeque};
use std::error::Error;
use std::str::FromStr;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;

/// Placeholder routes are removed from this list as their pages are implemented.
const LATER: [&str; 6] = [
    "/tasks",
    "/worktrees",
    "/instances",
    "/demon-logs",
    "/bus-logs",
    "/info",
];

/// Extracts quoted attributes while keeping whitespace inside values.
fn attributes(mut text: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut result = Vec::new();
    loop {
        text = text.trim_start();
        if text.is_empty() || text == "/" {
            return Ok(result);
        }
        let end = text.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(text.len());
        let (name, rest) = text.split_at(end);
        text = rest.trim_start();
        if let Some(rest) = text.strip_prefix('=') {
            let rest = rest.trim_start();
            let quote = rest.chars().next().ok_or("missing attribute value")?;
            if quote != '"' && quote != '\'' {
                return Err(format!("unquoted attribute {name}"));
            }
            let rest = rest.strip_prefix(quote).ok_or("missing quote")?;
            let end = rest.find(quote).ok_or("unclosed attribute")?;
            let (value, remaining) = rest.split_at(end);
            result.push((name, value));
            text = remaining.strip_prefix(quote).ok_or("missing closing quote")?;
        } else {
            result.push((name, ""));
        }
    }
}

/// Checks balanced tags and unique IDs, and returns all local links.
fn links(html: &str) -> Result<Vec<String>, String> {
    let mut stack = Vec::new();
    let mut ids = BTreeSet::new();
    let mut links = Vec::new();
    for part in html.split('<').skip(1) {
        let (tag, _) = part.split_once('>').ok_or("unclosed tag")?;
        if tag.starts_with('!') {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            let previous = stack.pop();
            if previous != Some(name.trim()) {
                return Err(format!("closing {name}, expected {previous:?}"));
            }
            continue;
        }
        let end = tag.find(char::is_whitespace).unwrap_or(tag.len());
        let (name, attrs) = tag.split_at(end);
        for (key, value) in attributes(attrs)? {
            if key == "id" && !ids.insert(value) {
                return Err(format!("duplicate id {value}"));
            }
            if key == "href" && value.starts_with('/') && !value.starts_with("//") {
                links.push(value.replace("&amp;", "&"));
            }
        }
        if !matches!(
            name,
            "area"
                | "base"
                | "br"
                | "col"
                | "embed"
                | "hr"
                | "img"
                | "input"
                | "link"
                | "meta"
                | "param"
                | "source"
                | "track"
                | "wbr"
        ) {
            stack.push(name);
        }
    }
    if !stack.is_empty() {
        return Err(format!("open tags: {stack:?}"));
    }
    Ok(links)
}

#[test]
fn crawler_rejects_duplicate_ids_and_open_or_mismatched_tags() {
    assert_eq!(links("<p id=\"a\"></p><b id=\"a\"></b>"), Err("duplicate id a".into()));
    assert_eq!(links("<main>"), Err("open tags: [\"main\"]".into()));
    assert_eq!(links("<p></main>"), Err("closing main, expected Some(\"p\")".into()));
    assert_eq!(links("<p"), Err("unclosed tag".into()));
}

#[test]
fn crawler_accepts_escaped_attributes_void_tags_and_unicode() {
    assert_eq!(
        links(
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><a aria-label=\"日本 語\" href=\"/x?a=1&amp;b=2\">Zażółć &lt;</a><svg hidden><path d=\"M 1 2\"></path></svg></body></html>"
        ),
        Ok(vec!["/x?a=1&b=2".into()])
    );
}

#[tokio::test]
async fn every_reachable_page_has_valid_markup_and_working_links() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    // A team with items, a closed one and a stopped one: the pages of the teams are reached and checked too.
    std::fs::write(
        directory.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    std::fs::write(
        directory.path().join("agents.toml"),
        "[web]\nlisten = \"127.0.0.1:8787\"\n\n[agents.claude-1]\ncli = \"claude\"\n\n[agents.codex-1]\ncli = \"codex\"\n\n[agents.worker-1]\ncli = \"codex\"\n\n[investigators.inv-opus]\ncli = \"claude\"\n\n[investigators.inv-codex]\ncli = \"codex\"\n\n[investigators.inv-gemini]\ncli = \"gemini\"\n\n[tiers]\nnormal = [\"claude-1\", \"codex-1\"]\nworkers = [\"worker-1\"]\n",
    )?;
    let database = agent_runtime::history::HistoryDb::open(
        &directory.path().join("history.db"),
        agent_core::history::MaxTextBytes::default(),
    )?;
    drop(database);
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                stopped.await.expect("crawler sends shutdown");
            })
            .await
    });
    let result = async {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build()?;
        let mut pending = VecDeque::from([String::from("/")]);
        let mut visited = BTreeSet::new();
        while let Some(path) = pending.pop_front() {
            // A link into a page built by a later item is not followed until that page exists.
            let later = LATER.contains(&path.as_str()) || path.starts_with("/task/");
            if later || !visited.insert(path.clone()) {
                continue;
            }
            let response = client.get(format!("http://{address}{path}")).send().await?;
            assert_eq!(response.status(), reqwest::StatusCode::OK, "{path}");
            if response
                .headers()
                .get("content-type")
                .is_some_and(|value| value == "text/html; charset=utf-8")
            {
                pending.extend(links(&response.text().await?).map_err(std::io::Error::other)?);
            }
        }
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    stop.send(()).expect("server is listening");
    server.await??;
    result
}
