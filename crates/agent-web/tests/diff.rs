//! The diff page: `GET /diff/<task>` shows the diff of a worktree against `main`.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// The result of a test.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Runs git with `arguments` in `dir`, with a fixed identity, and fails on a non-zero exit.
fn git(dir: &Path, arguments: &[&str]) -> TestResult {
    let status = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Example", "-c", "user.email=agent@example.com"])
        .args(arguments)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {arguments:?} failed in {}", dir.display()).into())
    }
}

/// Requests `path` from a dashboard on `home` through a real loopback listener.
async fn get(home: &tempfile::TempDir, path: &str) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, body))
}

/// A home with a worktree `task-20261111-100001-aaaa` on branch `agents/stuff` that has one added and one removed line against `main`,
/// plus `task-20261111-100003-cccc` (detached).
fn home_with_branched_worktree() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100001-aaaa";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    std::fs::write(work.join("file.txt"), "line one\nline two\n")?;
    git(&work, &["add", "file.txt"])?;
    git(&work, &["commit", "-q", "-m", "Base"])?;
    git(&work, &["checkout", "-q", "-b", "agents/stuff"])?;
    std::fs::write(work.join("file.txt"), "line one\nline three\n")?;
    git(&work, &["add", "file.txt"])?;
    git(&work, &["commit", "-q", "-m", "Change line two to line three"])?;
    // Create a detached worktree.
    let det_id = "task-20261111-100003-cccc";
    let detached = repo.join(det_id);
    std::fs::create_dir_all(&detached)?;
    git(&detached, &["init", "-q", "-b", "main"])?;
    git(&detached, &["commit", "-q", "--allow-empty", "-m", "Detached commit"])?;
    git(&detached, &["checkout", "-q", "--detach", "HEAD"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    Ok(home)
}

#[tokio::test]
async fn a_branch_with_added_and_removed_lines_shows_colored_spans() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-20261111-100001-aaaa").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The file name appears in the stat.
    assert!(body.contains(">file.txt<"), "the stat names the file: {body}");
    // An added line has class="add".
    assert!(body.contains("class=\"add\""), "the diff has an added line: {body}");
    // A removed line has class="del".
    assert!(body.contains("class=\"del\""), "the diff has a removed line: {body}");
    Ok(())
}

#[tokio::test]
async fn an_unknown_task_is_404() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-20261111-235959-zzzz").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body.contains("no worktree for task-20261111-235959-zzzz"),
        "the page says the task is unknown: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_directory_with_no_main_branch_is_404() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let work = repo.join("task-20261111-100002-bbbb");
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "other"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Only branch"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/diff/task-20261111-100002-bbbb").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body.contains("no branch main in widgets"),
        "the page names the repository: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_pushed_branch_has_both_links_on_the_worktrees_page() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100004-dddd";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(
        &work,
        &["remote", "add", "origin", "https://github.com/octo/widgets.git"],
    )?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "First"])?;
    git(&work, &["checkout", "-q", "-b", "agents/pushed"])?;
    git(&work, &["update-ref", "refs/remotes/origin/agents/pushed", "HEAD"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    // The diff link is there.
    assert!(
        body.contains(&format!("href=\"/diff/{task_id}\"")),
        "the pushed branch has a diff link: {body}"
    );
    // The GitHub link is there.
    assert!(
        body.contains("href=\"https://github.com/octo/widgets/compare/main...agents/pushed\""),
        "the pushed branch has a GitHub link: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_local_branch_has_only_the_diff_link_on_the_worktrees_page() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100005-eeee";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(
        &work,
        &["remote", "add", "origin", "https://github.com/octo/widgets.git"],
    )?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "First"])?;
    git(&work, &["checkout", "-q", "-b", "agents/local"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    // The diff link is there.
    assert!(
        body.contains(&format!("href=\"/diff/{task_id}\"")),
        "the local branch has a diff link: {body}"
    );
    // No GitHub comparison link.
    assert!(
        !body.contains("compare/main...agents/local"),
        "the local branch has no GitHub link: {body}"
    );
    Ok(())
}

/// Creates a 3 MiB file in a worktree (just over the 2 MiB diff limit).
fn home_with_large_diff() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100006-ffff";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    std::fs::write(work.join("small.txt"), "base\n")?;
    git(&work, &["add", "small.txt"])?;
    git(&work, &["commit", "-q", "-m", "Base"])?;
    git(&work, &["checkout", "-q", "-b", "agents/big"])?;
    // Write a file larger than 2 MiB so the diff exceeds the limit.
    std::fs::write(work.join("big.bin"), vec![b'x'; 3 * 1024 * 1024])?;
    git(&work, &["add", "big.bin"])?;
    git(&work, &["commit", "-q", "-m", "Large file"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    Ok(home)
}

#[tokio::test]
async fn a_diff_larger_than_2_mib_is_cut_and_shows_the_cut_line() -> TestResult {
    let home = home_with_large_diff()?;
    let (status, body) = get(&home, "/diff/task-20261111-100006-ffff").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("diff cut at 2 MiB"), "the cut line is shown: {body}");
    assert!(
        body.contains("1 file changed"),
        "the number of files changed is shown: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_task_id_that_is_not_one_is_404_with_no_worktree() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/not-a-task").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains("no worktree for not-a-task"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_patch_has_exactly_one_added_and_one_removed_line_span() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-20261111-100001-aaaa").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.matches("<span class=\"add\">").count(), 1, "{body}");
    assert_eq!(body.matches("<span class=\"del\">").count(), 1, "{body}");
    assert!(body.contains("<span class=\"add\">+line three</span>"), "{body}");
    assert!(body.contains("<span class=\"del\">-line two</span>"), "{body}");
    assert!(
        body.contains("<span class=\"file\">diff --git a/file.txt b/file.txt</span>"),
        "{body}"
    );
    assert!(body.contains("<span class=\"hunk\">@@"), "{body}");
    assert!(body.contains("<pre id=\"diff-stat\">"), "{body}");
    assert!(body.contains("agents/stuff"), "the heading names the branch: {body}");
    Ok(())
}

#[tokio::test]
async fn the_cut_line_counts_the_files_of_the_stat() -> TestResult {
    let home = home_with_large_diff()?;
    let (status, body) = get(&home, "/diff/task-20261111-100006-ffff").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("diff cut at 2 MiB: 1 files changed"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_failing_git_is_503_without_a_path() -> TestResult {
    let home = tempfile::tempdir()?;
    let work = home
        .path()
        .join("worktrees")
        .join("widgets")
        .join("task-20261111-100007-gggg");
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Base"])?;
    // An unborn branch: `main` exists, `HEAD` names no commit, so `git diff main...HEAD` fails.
    git(&work, &["checkout", "-q", "--orphan", "agents/unborn"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/diff/task-20261111-100007-gggg").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body.contains("git failed"),
        "the page names the kind of failure: {body}"
    );
    let root = home.path().to_str().ok_or("temp path is not UTF-8")?;
    assert!(!body.contains(root), "the page names no path: {body}");
    Ok(())
}

#[tokio::test]
async fn a_detached_worktree_has_no_links_on_the_worktrees_page() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("href=\"/diff/task-20261111-100001-aaaa\""), "{body}");
    assert!(!body.contains("/diff/task-20261111-100003-cccc"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_stylesheet_colours_the_lines_of_the_diff() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, css) = get(&home, "/static/app.css").await?;
    assert_eq!(status, StatusCode::OK, "{css}");
    for selector in ["#diff .add", "#diff .del", "#diff .hunk", "#diff .file"] {
        assert!(css.contains(selector), "{selector} has a rule: {css}");
    }
    assert!(css.contains("overflow-x: auto"), "{css}");
    Ok(())
}

/// A home with the worktree `task` under `worktrees/widgets` and an empty state, the directory made but left empty.
fn home_with_empty_worktree(task: &str) -> Result<(tempfile::TempDir, std::path::PathBuf), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let work = home.path().join("worktrees").join("widgets").join(task);
    std::fs::create_dir_all(&work)?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    Ok((home, work))
}

/// Asserts that `body` is a 503 page naming `failure` and no path of `home`.
fn assert_unavailable(home: &tempfile::TempDir, status: StatusCode, body: &str, failure: &str) -> TestResult {
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.contains(failure), "the page names the kind of failure: {body}");
    let root = home.path().to_str().ok_or("temp path is not UTF-8")?;
    assert!(!body.contains(root), "the page names no path: {body}");
    Ok(())
}

#[tokio::test]
async fn a_directory_that_is_not_a_checkout_is_503_git_failed() -> TestResult {
    let (home, _work) = home_with_empty_worktree("task-20261111-100008-hhhh")?;
    let (status, body) = get(&home, "/diff/task-20261111-100008-hhhh").await?;
    assert_unavailable(&home, status, &body, "git failed")
}

#[tokio::test]
async fn a_checkout_with_a_broken_git_config_is_503_git_failed() -> TestResult {
    let (home, work) = home_with_empty_worktree("task-20261111-100009-iiii")?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Base"])?;
    std::fs::write(work.join(".git").join("config"), "[invalid\n")?;
    let (status, body) = get(&home, "/diff/task-20261111-100009-iiii").await?;
    assert_unavailable(&home, status, &body, "git failed")
}

#[tokio::test]
async fn a_repository_directory_that_cannot_be_searched_is_503_unreadable() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let (home, _work) = home_with_empty_worktree("task-20261111-100010-jjjj")?;
    let repo = home.path().join("worktrees").join("widgets");
    // Listable, not searchable: the entries can be named, not looked into.
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o600))?;
    let answer = get(&home, "/diff/task-20261111-100010-jjjj").await;
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755))?;
    let (status, body) = answer?;
    assert_unavailable(&home, status, &body, "a file cannot be read")
}

/// The number of lines of the file of [`home_with_numbered_lines`]: 100 bytes each, about 3 MiB together.
const NUMBERED_LINES: usize = 31_000;

/// A home whose worktree `task-20261111-100011-kkkk` adds a file of [`NUMBERED_LINES`] lines, line `i` being `i`
/// with leading zeros to 99 digits.
fn home_with_numbered_lines() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let (home, work) = home_with_empty_worktree("task-20261111-100011-kkkk")?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Base"])?;
    git(&work, &["checkout", "-q", "-b", "agents/lines"])?;
    let mut text = String::with_capacity(NUMBERED_LINES * 100);
    for line in 0..NUMBERED_LINES {
        writeln!(text, "{line:0>99}")?;
    }
    std::fs::write(work.join("lines.txt"), text)?;
    git(&work, &["add", "lines.txt"])?;
    git(&work, &["commit", "-q", "-m", "Many lines"])?;
    Ok(home)
}

#[tokio::test]
async fn a_cut_patch_keeps_every_whole_line_that_fits_in_2_mib() -> TestResult {
    const LIMIT: usize = 2 * 1024 * 1024;
    // `+`, 99 digits and the line break.
    const PATCH_LINE: usize = 101;
    // The header of a new file's patch is far shorter than this.
    const HEADER_AT_MOST: usize = 512;
    let home = home_with_numbered_lines()?;
    let (status, body) = get(&home, "/diff/task-20261111-100011-kkkk").await?;
    assert_eq!(status, StatusCode::OK, "{}", body.get(..2000).unwrap_or(&body));
    assert!(body.contains("diff cut at 2 MiB: 1 files changed"));
    let added: Vec<&str> = body
        .split("<span class=\"add\">")
        .skip(1)
        .map(|rest| rest.split("</span>").next().unwrap_or_default())
        .collect();
    for (line, text) in added.iter().enumerate() {
        assert_eq!(*text, format!("+{line:0>99}"), "line {line} is whole and in its place");
    }
    let kept = added.len() * PATCH_LINE;
    assert!(kept <= LIMIT, "{} lines kept: more than 2 MiB", added.len());
    assert!(
        kept + PATCH_LINE + HEADER_AT_MOST > LIMIT,
        "{} lines kept: another whole line would have fit",
        added.len()
    );
    Ok(())
}

/// The declarations of every rule of `css` whose selector is `selector`, in their order in the file, each with the
/// byte where its rule starts.
fn rules<'a>(css: &'a str, selector: &str) -> Vec<(usize, &'a str)> {
    let opening = format!("{selector} {{");
    css.match_indices(&opening)
        .map(|(start, _)| {
            let body = css.get(start + opening.len()..).unwrap_or_default();
            (start, body.split('}').next().unwrap_or_default())
        })
        .collect()
}

#[tokio::test]
async fn the_stylesheet_gives_each_kind_of_line_its_look_in_both_schemes() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, css) = get(&home, "/static/app.css").await?;
    assert_eq!(status, StatusCode::OK);
    let boxes = rules(&css, "#diff, #diff-stat");
    let (_, box_rule) = boxes.first().ok_or("no rule for the diff boxes")?;
    assert!(box_rule.contains("font-family: ui-monospace"), "{box_rule}");
    assert!(box_rule.contains("monospace;"), "{box_rule}");
    assert!(box_rule.contains("white-space: pre;"), "{box_rule}");
    assert!(box_rule.contains("overflow-x: auto;"), "{box_rule}");
    let file = rules(&css, "#diff .file");
    assert!(
        file.iter().any(|(_, rule)| rule.contains("font-weight: 700")),
        "{file:?}"
    );
    for selector in ["#diff .add", "#diff .del", "#diff .hunk"] {
        let found = rules(&css, selector);
        let light = found.first();
        let light_at = light.map_or(0, |(start, _)| *start);
        // The dark scheme is the next dark media block after the light rule.
        let dark = css
            .get(light_at..)
            .and_then(|rest| rest.find("@media (prefers-color-scheme: dark)"))
            .ok_or(format!("no dark scheme after the {selector} rule"))?
            + light_at;
        let darkened = found.iter().find(|(start, _)| *start > dark);
        for (scheme, rule) in [("light", light), ("dark", darkened)] {
            let (_, rule) = rule.ok_or(format!("{selector} has no {scheme} rule"))?;
            assert!(rule.contains("background: #"), "{selector} {scheme}: {rule}");
            assert!(rule.contains("color: #"), "{selector} {scheme}: {rule}");
        }
    }
    Ok(())
}
