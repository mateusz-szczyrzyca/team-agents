//! The `/info` page over HTTP: the versions, a repository of the worktrees directory with its branches, and GitHub's
//! answer, kept for a minute. The repository and GitHub are local: a temporary git repository and a fake GitHub.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The token the tests write to `secrets.toml`; the page must never show it.
const TOKEN: &str = "ghp_example_token_0123";

/// The commit time of the branch `alpha`, in seconds after the epoch.
const FIRST: i64 = 1_700_000_000;

/// The commit time of the branch `main`, later than [`FIRST`].
const SECOND: i64 = 1_700_000_500;

/// The test result: any error stops the test with its message.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Runs `git` in `dir` with the given arguments, with the commit dates set to `date` when one is given.
fn git(dir: &Path, date: Option<i64>, arguments: &[&str]) -> TestResult {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Example", "-c", "user.email=example@example.com"])
        .args(arguments);
    if let Some(seconds) = date {
        command
            .env("GIT_AUTHOR_DATE", format!("@{seconds} +0000"))
            .env("GIT_COMMITTER_DATE", format!("@{seconds} +0000"));
    }
    if command.status()?.success() {
        Ok(())
    } else {
        Err(format!("git {arguments:?} failed in {}", dir.display()).into())
    }
}

/// Writes `agents.toml` with the API base of GitHub and, when `token` is set, `secrets.toml` with the token.
fn write_settings(home: &Path, api_base: Option<&str>, token: bool) -> io::Result<()> {
    let agents = match api_base {
        Some(base) => format!("[github]\napi_base = \"{base}\"\n"),
        None => String::new(),
    };
    std::fs::write(home.join("agents.toml"), agents)?;
    if token {
        let path = home.join("secrets.toml");
        std::fs::write(&path, format!("github_token = \"{TOKEN}\"\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// A home whose worktrees directory holds the repository `widgets`, with an origin on GitHub, the branch `alpha` at the
/// older commit and the branch `main` at the newer one.
fn home_with_repository(api_base: Option<&str>, token: bool) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let checkout = home.path().join("worktrees").join("widgets").join("task-1");
    std::fs::create_dir_all(&checkout)?;
    git(&checkout, None, &["init", "-q", "-b", "main"])?;
    git(
        &checkout,
        None,
        &["remote", "add", "origin", "https://github.com/octo/widgets.git"],
    )?;
    git(
        &checkout,
        Some(FIRST),
        &["commit", "-q", "--allow-empty", "-m", "First commit"],
    )?;
    git(&checkout, None, &["branch", "alpha"])?;
    git(
        &checkout,
        Some(SECOND),
        &["commit", "-q", "--allow-empty", "-m", "Second commit"],
    )?;
    write_settings(home.path(), api_base, token)?;
    Ok(home)
}

/// A dashboard on `home` behind a loopback listener; the server stops when the returned handle is aborted.
async fn serve(
    home: &tempfile::TempDir,
) -> Result<(String, tokio::task::JoinHandle<io::Result<()>>), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, router_with_home(Home::new(&root))).await });
    Ok((format!("http://{address}"), server))
}

/// A pull request as GitHub lists it: number 7, from `agents/widgets/item-1` into `main`.
fn pull_json() -> Value {
    json!({
        "number": 7,
        "html_url": "https://github.com/octo/widgets/pull/7",
        "node_id": "PR_kwDOexample",
        "title": "Add the thing",
        "body": "Does the thing.",
        "state": "open",
        "draft": true,
        "merged": false,
        "mergeable": null,
        "user": {"login": "ms-ai-agents"},
        "head": {"ref": "agents/widgets/item-1", "sha": "0123456789abcdef0123456789abcdef01234567", "repo": {"full_name": "octo/widgets"}},
        "base": {"ref": "main", "sha": "fedcba9876543210fedcba9876543210fedcba98", "repo": {"full_name": "octo/widgets"}}
    })
}

/// A fake GitHub: answers the two list calls of `octo/widgets` and counts how often each one is asked.
struct FakeGitHub {
    /// The API base to put in `agents.toml`.
    base: String,
    /// How often the open pull requests were asked for.
    pulls: Arc<AtomicUsize>,
    /// How often the branches were asked for.
    branches: Arc<AtomicUsize>,
    /// How many answers the fake could not write; a task spawned by the fake cannot fail a test by panicking.
    write_failures: Arc<AtomicUsize>,
    /// The task that accepts the connections; aborted when the fake is dropped with its test.
    accepting: tokio::task::JoinHandle<()>,
}

impl Drop for FakeGitHub {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// Starts the fake GitHub on a loopback port.
async fn fake_github() -> Result<FakeGitHub, Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let pulls = Arc::new(AtomicUsize::new(0));
    let branches = Arc::new(AtomicUsize::new(0));
    let write_failures = Arc::new(AtomicUsize::new(0));
    let (pulls_count, branches_count) = (Arc::clone(&pulls), Arc::clone(&branches));
    let failures_count = Arc::clone(&write_failures);
    let accepting = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (pulls, branches) = (Arc::clone(&pulls_count), Arc::clone(&branches_count));
            let write_failures = Arc::clone(&failures_count);
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let Ok(read) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(chunk.get(..read).unwrap_or_default());
                }
                let head = String::from_utf8_lossy(&request);
                let target = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
                let body = if target.starts_with("/repos/octo/widgets/pulls") {
                    pulls.fetch_add(1, Ordering::SeqCst);
                    json!([pull_json()]).to_string()
                } else if target.starts_with("/repos/octo/widgets/branches") {
                    branches.fetch_add(1, Ordering::SeqCst);
                    json!([{"name": "main", "commit": {"sha": "0123456789abcdef0123456789abcdef01234567"}}]).to_string()
                } else {
                    String::from("[]")
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                if socket.write_all(reply.as_bytes()).await.is_err() {
                    write_failures.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    Ok(FakeGitHub {
        base,
        pulls,
        branches,
        write_failures,
        accepting,
    })
}

/// The page at `/info` of `base`, with its status and its body.
async fn info_page(base: &str) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let response = reqwest::get(format!("{base}/info")).await?;
    let status = response.status();
    Ok((status, response.text().await?))
}

#[tokio::test]
async fn the_page_shows_the_versions_and_the_branches_newest_first() -> TestResult {
    let home = home_with_repository(None, false)?;
    let (base, server) = serve(&home).await?;
    let (status, body) = info_page(&base).await?;
    server.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("This page comes in a later item"), "{body}");
    for name in ["agent-web", "agent-core", "agent-runtime", "agent"] {
        assert!(body.contains(&format!("data-crate=\"{name}\"")), "{name}: {body}");
    }
    assert!(body.contains("data-repo=\"widgets\""), "{body}");
    assert!(body.contains("data-git-size=\""), "{body}");
    let main = body.find("data-branch=\"main\"").ok_or("main is not listed")?;
    let alpha = body.find("data-branch=\"alpha\"").ok_or("alpha is not listed")?;
    assert!(main < alpha, "the newer branch comes first: {body}");
    Ok(())
}

#[tokio::test]
async fn a_github_that_does_not_answer_is_a_line_and_the_page_still_answers() -> TestResult {
    let github = status_github(500).await?;
    let home = home_with_repository(Some(&github.base), true)?;
    let (base, server) = serve(&home).await?;
    let (status, body) = info_page(&base).await?;
    server.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("data-remote=\"unavailable\""), "{body}");
    assert!(!body.contains(TOKEN), "the token must never be shown: {body}");
    Ok(())
}

#[tokio::test]
async fn github_is_asked_once_within_a_minute_and_the_answer_is_shown_again() -> TestResult {
    let github = fake_github().await?;
    let home = home_with_repository(Some(&github.base), true)?;
    let (base, server) = serve(&home).await?;
    let (first_status, first) = info_page(&base).await?;
    let (second_status, second) = info_page(&base).await?;
    server.abort();
    assert_eq!(first_status, StatusCode::OK, "{first}");
    assert_eq!(second_status, StatusCode::OK, "{second}");
    assert!(second.contains("data-remote=\"known\""), "{second}");
    assert!(second.contains("data-remote-branch=\"main\""), "{second}");
    assert!(second.contains("data-pull=\"7\""), "{second}");
    assert_eq!(
        github.pulls.load(Ordering::SeqCst),
        1,
        "the pull requests are asked once"
    );
    assert_eq!(github.branches.load(Ordering::SeqCst), 1, "the branches are asked once");
    assert_eq!(
        github.write_failures.load(Ordering::SeqCst),
        0,
        "the fake GitHub could not write an answer"
    );
    Ok(())
}

/// Adds the repository `name` to the worktrees directory of `home`: a checkout with one commit and an origin on GitHub
/// under `octo/<name>`.
fn add_repository(home: &Path, name: &str) -> TestResult {
    let checkout = home.join("worktrees").join(name).join("task-1");
    std::fs::create_dir_all(&checkout)?;
    git(&checkout, None, &["init", "-q", "-b", "main"])?;
    git(
        &checkout,
        None,
        &[
            "remote",
            "add",
            "origin",
            &format!("https://github.com/octo/{name}.git"),
        ],
    )?;
    git(
        &checkout,
        Some(FIRST),
        &["commit", "-q", "--allow-empty", "-m", "First commit"],
    )?;
    Ok(())
}

/// Makes `count` more branches in the first checkout of the repository `name`, in one call of `git update-ref --stdin`.
fn add_branches(home: &Path, name: &str, count: usize) -> TestResult {
    use std::io::Write;
    let checkout = home.join("worktrees").join(name).join("task-1");
    let mut child = Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["update-ref", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("git has no standard input")?;
    for number in 0..count {
        writeln!(stdin, "create refs/heads/bulk-{number:05} HEAD")?;
    }
    drop(stdin);
    if child.wait()?.success() {
        Ok(())
    } else {
        Err("git update-ref --stdin failed".into())
    }
}

/// Makes a branch in the repository `name` whose name is not UTF-8, so that git's branch list is not text.
fn add_branch_whose_name_is_not_text(home: &Path, name: &str) -> TestResult {
    use std::os::unix::ffi::OsStrExt;
    let checkout = home.join("worktrees").join(name).join("task-1");
    let reference = std::ffi::OsStr::from_bytes(b"refs/heads/bad-\xff\xfe");
    let status = Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .arg("update-ref")
        .arg(reference)
        .arg("HEAD")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err("git update-ref failed".into())
    }
}

/// A fake GitHub that answers every list call with `status` and counts the calls.
struct StatusGitHub {
    /// The API base to put in `agents.toml`.
    base: String,
    /// How many requests were made.
    calls: Arc<AtomicUsize>,
    /// The task that accepts the connections; aborted when the fake is dropped with its test.
    accepting: tokio::task::JoinHandle<()>,
}

impl Drop for StatusGitHub {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// Reads the head of one request from `socket`; `None` when the client went away first.
async fn read_request_target(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        request.extend_from_slice(chunk.get(..read)?);
    }
    let head = String::from_utf8_lossy(&request);
    Some(head.split_whitespace().nth(1).unwrap_or_default().to_owned())
}

/// Starts a fake GitHub on a loopback port that answers every request with `status` and an empty JSON body.
async fn status_github(status: u16) -> Result<StatusGitHub, Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let accepting = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let counted = Arc::clone(&counted);
            tokio::spawn(async move {
                if read_request_target(&mut socket).await.is_none() {
                    return;
                }
                counted.fetch_add(1, Ordering::SeqCst);
                let reply = format!(
                    "HTTP/1.1 {status} Error\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
                );
                // The client may have gone away: the test reads the count, not this write.
                if socket.write_all(reply.as_bytes()).await.is_err() {
                    counted.fetch_add(1_000_000, Ordering::SeqCst);
                }
            });
        }
    });
    Ok(StatusGitHub { base, calls, accepting })
}

/// A fake GitHub that holds each branch list until `expected` of them are being asked for at once, and records the most
/// that were. A page that asks one repository after another never gets more than one.
struct GatedGitHub {
    /// The API base to put in `agents.toml`.
    base: String,
    /// The most branch lists that were being asked for at the same moment.
    peak: Arc<AtomicUsize>,
    /// The task that accepts the connections; aborted when the fake is dropped with its test.
    accepting: tokio::task::JoinHandle<()>,
}

impl Drop for GatedGitHub {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// How long the gated fake holds a branch list for the other one, at most: a page that asks one at a time is let go.
const GATE_ROUNDS: usize = 200;

/// Starts the gated fake GitHub on a loopback port.
async fn gated_github(expected: usize) -> Result<GatedGitHub, Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let waiting = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (waiting_count, peak_count) = (Arc::clone(&waiting), Arc::clone(&peak));
    let accepting = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (waiting, peak) = (Arc::clone(&waiting_count), Arc::clone(&peak_count));
            tokio::spawn(async move {
                let Some(target) = read_request_target(&mut socket).await else {
                    return;
                };
                if target.contains("/branches") {
                    let now = waiting.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    for _ in 0..GATE_ROUNDS {
                        if waiting.load(Ordering::SeqCst) >= expected {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    waiting.fetch_sub(1, Ordering::SeqCst);
                }
                let reply = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n[]";
                // The client may have gone away: the test reads the peak, not this write.
                if socket.write_all(reply.as_bytes()).await.is_err() {
                    peak.fetch_add(1_000_000, Ordering::SeqCst);
                }
            });
        }
    });
    Ok(GatedGitHub { base, peak, accepting })
}

#[tokio::test]
async fn a_repository_with_thousands_of_branches_is_listed_and_the_page_answers() -> TestResult {
    let home = home_with_repository(None, false)?;
    add_branches(home.path(), "widgets", 5_000)?;
    let (base, server) = serve(&home).await?;
    let (status, body) = info_page(&base).await?;
    server.abort();
    assert_eq!(status, StatusCode::OK, "the page must not time out");
    assert!(
        body.contains("data-branch=\"bulk-00000\""),
        "the first bulk branch is listed"
    );
    assert!(
        body.contains("data-branch=\"bulk-04999\""),
        "the last bulk branch is listed"
    );
    Ok(())
}

#[tokio::test]
async fn the_git_directory_size_shown_is_the_size_that_was_measured() -> TestResult {
    let home = home_with_repository(None, false)?;
    let (base, server) = serve(&home).await?;
    let mut shown = String::new();
    // The size is measured in the background: ask again until the page has it, for at most ten seconds.
    for _ in 0..200 {
        let (_, body) = info_page(&base).await?;
        shown = body
            .split("data-git-size=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_default()
            .to_owned();
        if shown != "measuring" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    server.abort();
    let bytes: u64 = shown
        .parse()
        .map_err(|error| format!("the size {shown:?} is not a number: {error}"))?;
    assert!(bytes > 0, "a .git directory with a commit takes room on disk");
    Ok(())
}

#[tokio::test]
async fn a_failed_github_answer_is_kept_for_a_minute_like_a_good_one() -> TestResult {
    let github = status_github(500).await?;
    let home = home_with_repository(Some(&github.base), true)?;
    let (base, server) = serve(&home).await?;
    let (_, first) = info_page(&base).await?;
    let (_, second) = info_page(&base).await?;
    server.abort();
    assert!(first.contains("data-remote=\"unavailable\""), "{first}");
    assert!(second.contains("data-remote=\"unavailable\""), "{second}");
    assert_eq!(
        github.calls.load(Ordering::SeqCst),
        1,
        "the second load must come from the cache"
    );
    Ok(())
}

#[tokio::test]
async fn the_repositories_are_asked_of_github_at_the_same_time() -> TestResult {
    let github = gated_github(2).await?;
    let home = home_with_repository(Some(&github.base), true)?;
    add_repository(home.path(), "gadgets")?;
    let (base, server) = serve(&home).await?;
    let (status, body) = info_page(&base).await?;
    server.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        github.peak.load(Ordering::SeqCst),
        2,
        "both repositories are asked before either is answered"
    );
    Ok(())
}

#[tokio::test]
async fn a_repository_whose_branches_cannot_be_read_is_a_line_and_the_others_are_shown() -> TestResult {
    let home = home_with_repository(None, false)?;
    add_repository(home.path(), "broken")?;
    add_branch_whose_name_is_not_text(home.path(), "broken")?;
    let (base, server) = serve(&home).await?;
    let (status, body) = info_page(&base).await?;
    server.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("data-repo=\"broken\""), "{body}");
    assert!(body.contains("data-local=\"unavailable\""), "{body}");
    assert!(
        body.contains("data-branch=\"main\""),
        "the other repository is shown: {body}"
    );
    Ok(())
}

/// Breaks the git configuration of the checkout `name` in the worktrees directory of `home`, so that git cannot read
/// it: a line that git refuses makes every command in the checkout fail.
fn break_config(home: &Path, name: &str) -> TestResult {
    use std::io::Write;
    let config = home
        .join("worktrees")
        .join(name)
        .join("task-1")
        .join(".git")
        .join("config");
    let mut file = std::fs::OpenOptions::new().append(true).open(config)?;
    file.write_all(b"[remote\n")?;
    Ok(())
}

#[tokio::test]
async fn a_checkout_that_git_cannot_read_is_a_line_and_the_others_are_shown() -> TestResult {
    let home = home_with_repository(None, false)?;
    add_repository(home.path(), "broken")?;
    break_config(home.path(), "broken")?;
    let (base, server) = serve(&home).await?;
    let (status, body) = info_page(&base).await?;
    server.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("data-repo=\"broken\""),
        "a checkout that git cannot read is still a section of the page: {body}"
    );
    assert!(
        body.contains("data-local=\"unavailable\""),
        "its branches are a line: {body}"
    );
    assert!(
        body.contains("data-branch=\"main\""),
        "the other repository is shown: {body}"
    );
    Ok(())
}

/// The value of the attribute `name` of the first element that has it in `body`, or an empty text.
fn attribute(body: &str, name: &str) -> String {
    body.split(&format!("{name}=\""))
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn each_worktree_of_a_repository_is_listed_with_its_measured_size() -> TestResult {
    let home = home_with_repository(None, false)?;
    std::fs::write(
        home.path()
            .join("worktrees")
            .join("widgets")
            .join("task-1")
            .join("notes.txt"),
        vec![b'x'; 64 * 1024],
    )?;
    let (base, server) = serve(&home).await?;
    let mut body = String::new();
    // The worktrees are measured in the background: ask again until the page has the size, for at most ten seconds.
    for _ in 0..200 {
        body = info_page(&base).await?.1;
        if attribute(&body, "data-worktree-size") != "measuring" && body.contains("data-worktree-size=\"") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    server.abort();
    assert_eq!(attribute(&body, "data-worktrees-count"), "1", "{body}");
    assert_eq!(attribute(&body, "data-worktree"), "task-1", "{body}");
    let shown = attribute(&body, "data-worktree-size");
    let bytes: u64 = shown
        .parse()
        .map_err(|error| format!("the size {shown:?} is not a number: {error}"))?;
    assert!(
        bytes >= 64 * 1024,
        "the worktree holds a file of 64 KiB, measured {bytes}"
    );
    assert_eq!(
        attribute(&body, "data-worktrees-bytes"),
        shown,
        "one worktree: the total is its size"
    );
    Ok(())
}
