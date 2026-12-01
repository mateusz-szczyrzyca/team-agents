//! Crawl the task pages: `/tasks` and every `/task/<id>` it links to, with the markup checks of `crawl.rs` (balanced
//! tags, unique IDs). `crawl.rs` keeps these links out of its crawl, so the pages are checked here.

use std::collections::BTreeSet;
use std::error::Error;
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;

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

/// Fetches `path` from the server at `address`, requires 200 and valid markup, and returns the local links of the page.
async fn page(client: &reqwest::Client, address: SocketAddr, path: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let response = client.get(format!("http://{address}{path}")).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{path}");
    Ok(links(&response.text().await?).map_err(std::io::Error::other)?)
}

#[tokio::test]
async fn the_task_pages_answer_200_with_valid_markup_and_are_linked_from_the_list() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(
        directory.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    std::fs::write(
        directory.path().join("agents.toml"),
        "[web]\nlisten = \"127.0.0.1:8787\"\n",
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
        let listed: BTreeSet<String> = page(&client, address, "/tasks")
            .await?
            .into_iter()
            .filter(|link| link.starts_with("/task/"))
            .collect();
        if listed.is_empty() {
            return Err::<(), Box<dyn Error>>("the list of tasks links to no task page".into());
        }
        for link in &listed {
            page(&client, address, link).await?;
        }
        Ok(())
    }
    .await;
    stop.send(()).expect("server is listening");
    server.await??;
    result
}
