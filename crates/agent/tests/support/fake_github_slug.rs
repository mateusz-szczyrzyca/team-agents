//! A fake GitHub on a loopback port for the tests of the autopilot: the few routes of the REST API the harness uses,
//! with the state of a repository's pull requests. It speaks just enough HTTP/1.1 for `reqwest` (one request per
//! connection, a body given by `Content-Length`) and merges into a bare repository that stands for the remote, so that
//! what a merge changes is what the next item of a team starts from.

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

/// The login of the account the harness acts as.
pub(super) const ACCOUNT: &str = "ms-ai-agents";

/// What the fake saw of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Seen {
    /// The method.
    pub(super) method: String,
    /// The path and the query.
    pub(super) target: String,
    /// The body, as text.
    pub(super) body: String,
}

impl Seen {
    /// The body as JSON; `Null` for a request without one.
    pub(super) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

/// A pull request of the fake.
#[derive(Debug, Clone)]
pub(super) struct Pull {
    /// Its number.
    pub(super) number: u32,
    /// Its title.
    pub(super) title: String,
    /// Its description.
    pub(super) body: String,
    /// Its head branch.
    pub(super) head: String,
    /// Its base branch.
    pub(super) base: String,
    /// Whether it is a draft.
    pub(super) draft: bool,
    /// Whether it was merged.
    pub(super) merged: bool,
    /// Whether it was closed.
    pub(super) closed: bool,
}

/// How the fake answers a merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeAnswer {
    /// It merges.
    Allow,
    /// It refuses with this status.
    Refuse(u16),
    /// It answers 409 "Head branch was modified" this many times, then merges as [`Self::Allow`].
    HeadMovedTimes(u32),
}

/// One repository the fake serves.
#[derive(Debug)]
struct Repo {
    /// The repository, as GitHub names it.
    slug: String,
    /// The bare repository that stands for the remote.
    origin: PathBuf,
    /// The pull requests, by number from 1.
    pulls: Vec<Pull>,
    /// The reviews posted, with the number of the pull request.
    reviews: Vec<(u32, Value)>,
    /// The comments posted, with the number of the pull request.
    comments: Vec<(u32, String)>,
    /// How a merge is answered.
    merge: MergeAnswer,
    /// The status the posting of a review is refused with, if it is.
    review_refusal: Option<u16>,
}

/// What the fake keeps.
#[derive(Debug)]
struct World {
    /// The repositories served, by their GitHub slug.
    repos: BTreeMap<String, Repo>,
    /// Every request, in order.
    seen: Vec<Seen>,
    /// The answer every call gets while GitHub is down: its status and message.
    outage: Option<(u16, String)>,
    /// The calls answered with a failure while the rest are answered: method, exact target and status.
    failing: Vec<(String, String, u16)>,
    /// The calls that are read and never answered: method and exact target.
    hanging: Vec<(String, String)>,
    /// The failures that wait for a number of calls to have been answered, see [`FakeGitHub::fail_calls_after`].
    armed: Vec<Armed>,
}

/// A failure that joins [`World::failing`] once enough calls of another kind have been seen.
#[derive(Debug)]
struct Armed {
    /// The method of the calls that are counted.
    method: String,
    /// The exact target of the calls that are counted.
    target: String,
    /// How many of those calls are to have been seen before the failure starts.
    after: usize,
    /// The failure: method, exact target and status.
    failing: (String, String, u16),
}

impl World {
    /// Moves the armed failures whose calls have all been answered into [`Self::failing`]. It runs right after a
    /// request is answered, so the request that comes after the last counted call is the first to meet the failure.
    fn start_armed_failures(&mut self) {
        let (ready, waiting): (Vec<Armed>, Vec<Armed>) =
            std::mem::take(&mut self.armed).into_iter().partition(|armed| {
                self.seen
                    .iter()
                    .filter(|seen| seen.method == armed.method && seen.target == armed.target)
                    .count()
                    >= armed.after
            });
        self.armed = waiting;
        self.failing.extend(ready.into_iter().map(|armed| armed.failing));
    }
}

/// A running fake GitHub; it stops when it is dropped.
#[derive(Debug)]
pub(super) struct FakeGitHub {
    /// Where it listens.
    addr: SocketAddr,
    /// What it keeps.
    world: Arc<Mutex<World>>,
    /// The accept loop.
    accept_loop: JoinHandle<()>,
}

impl FakeGitHub {
    /// Starts a fake of the repositories whose remotes are the bare repositories `origins`.
    pub(super) async fn start(origins: &[&Path]) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let repos = origins
            .iter()
            .map(|origin| {
                let slug = slug_from_origin(origin);
                (
                    slug.clone(),
                    Repo {
                        slug,
                        origin: origin.to_path_buf(),
                        pulls: Vec::new(),
                        reviews: Vec::new(),
                        comments: Vec::new(),
                        merge: MergeAnswer::Allow,
                        review_refusal: None,
                    },
                )
            })
            .collect();
        let world = Arc::new(Mutex::new(World {
            repos,
            seen: Vec::new(),
            outage: None,
            failing: Vec::new(),
            hanging: Vec::new(),
            armed: Vec::new(),
        }));
        let accept_loop = tokio::spawn(accept_loop(listener, Arc::clone(&world)));
        Ok(Self {
            addr,
            world,
            accept_loop,
        })
    }

    /// The base URL of the API.
    pub(super) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every request seen so far.
    pub(super) fn requests(&self) -> Vec<Seen> {
        self.world().seen.clone()
    }

    /// The requests with `method` whose path (without its query) is `path`.
    pub(super) fn calls(&self, method: &str, path: &str) -> Vec<Seen> {
        self.requests()
            .into_iter()
            .filter(|seen| seen.method == method && seen.target.split('?').next() == Some(path))
            .collect()
    }

    /// The pull requests of `slug`.
    pub(super) fn pulls(&self, slug: &str) -> Vec<Pull> {
        self.world().repos[slug].pulls.clone()
    }

    /// The reviews posted on pull request `number` of `slug`, as GitHub got them.
    pub(super) fn reviews(&self, slug: &str, number: u32) -> Vec<Value> {
        self.world().repos[slug]
            .reviews
            .iter()
            .filter(|(on, _)| *on == number)
            .map(|(_, review)| review.clone())
            .collect()
    }

    /// The comments posted on pull request `number` of `slug`.
    pub(super) fn comments(&self, slug: &str, number: u32) -> Vec<String> {
        self.world().repos[slug]
            .comments
            .iter()
            .filter(|(on, _)| *on == number)
            .map(|(_, text)| text.clone())
            .collect()
    }

    /// Makes the posting of a review on `slug` be refused with `status` from now on.
    pub(super) fn refuse_reviews(&self, slug: &str, status: u16) {
        self.world().repos.get_mut(slug).unwrap().review_refusal = Some(status);
    }

    /// Makes every call fail with `status` from now on, as an API that cannot be reached or is overloaded does.
    pub(super) fn fail_every_call(&self, status: u16) {
        self.world().outage = Some((status, "Service Unavailable".to_owned()));
    }

    /// Makes every `method` call of `target` (the exact path) fail with `status` from now on, while the other calls
    /// are answered: one call of GitHub that times out or is refused, and not the whole API.
    pub(super) fn fail_calls_to(&self, method: &str, target: &str, status: u16) {
        self.world()
            .failing
            .push((method.to_owned(), target.to_owned(), status));
    }

    /// Makes the `failing` calls (method, exact target, status) fail from the first request that follows the
    /// answer to the `seen.2`-th call of `seen.0` `seen.1` (method, exact target): the switch happens under the lock
    /// that answers the requests, so no request falls between the count and the failure, as one made by a test that
    /// polls would.
    pub(super) fn fail_calls_after(&self, seen: (&str, &str, usize), failing: (&str, &str, u16)) {
        self.world().armed.push(Armed {
            method: seen.0.to_owned(),
            target: seen.1.to_owned(),
            after: seen.2,
            failing: (failing.0.to_owned(), failing.1.to_owned(), failing.2),
        });
    }

    /// Makes every `method` call of `target` (the exact path) be recorded and never answered from now on, as an API
    /// that does not reply does: the call waits until its client gives up.
    pub(super) fn hang_calls_to(&self, method: &str, target: &str) {
        self.world().hanging.push((method.to_owned(), target.to_owned()));
    }

    /// Answers the `method` calls of `target` again.
    pub(super) fn answer_calls_to(&self, method: &str, target: &str) {
        let mut world = self.world();
        world
            .failing
            .retain(|(failing, path, _)| !(failing == method && path == target));
        world
            .hanging
            .retain(|(hanging, path)| !(hanging == method && path == target));
    }

    /// Answers every call again.
    pub(super) fn answer_again(&self) {
        self.world().outage = None;
    }

    /// Makes a merge of `slug` be answered as `answer` from now on.
    pub(super) fn answer_merges(&self, slug: &str, answer: MergeAnswer) {
        self.world().repos.get_mut(slug).unwrap().merge = answer;
    }

    /// The human closes pull request `number` of `slug` on GitHub without merging it.
    pub(super) fn closed_by_a_human(&self, slug: &str, number: u32) {
        let mut world = self.world();
        let repo = world.repos.get_mut(slug).unwrap();
        if let Some(pull) = repo.pulls.iter_mut().find(|pull| pull.number == number) {
            pull.closed = true;
        }
    }

    /// Reopens an unmerged pull request of `slug` without changing its head or published work.
    pub(super) fn reopened_by_a_human(&self, slug: &str, number: u32) {
        let mut world = self.world();
        let repo = world.repos.get_mut(slug).unwrap();
        let pull = repo.pulls.iter_mut().find(|pull| pull.number == number).unwrap();
        assert!(!pull.merged);
        pull.closed = false;
    }

    /// The human points pull request `number` of `slug` at another head branch of the remote.
    pub(super) fn head_changed_by_a_human(&self, slug: &str, number: u32, head: &str) {
        let mut world = self.world();
        let repo = world.repos.get_mut(slug).unwrap();
        if let Some(pull) = repo.pulls.iter_mut().find(|pull| pull.number == number) {
            head.clone_into(&mut pull.head);
        }
    }

    /// Someone else opens a pull request for the branch `head` of the remote of `slug`; its number.
    pub(super) fn foreign_pull(&self, slug: &str, head: &str) -> u32 {
        let mut world = self.world();
        let repo = world.repos.get_mut(slug).unwrap();
        let number = repo
            .pulls
            .iter()
            .map(|pull| pull.number)
            .max()
            .map_or(1, |last| last.saturating_add(1));
        repo.pulls.push(Pull {
            number,
            title: "Work of another team".to_owned(),
            body: String::new(),
            head: head.to_owned(),
            base: "main".to_owned(),
            draft: false,
            merged: false,
            closed: false,
        });
        number
    }

    /// The human merges pull request `number` of `slug` on GitHub.
    pub(super) fn merged_by_a_human(&self, slug: &str, number: u32) {
        let mut world = self.world();
        let repo = world.repos.get_mut(slug).unwrap();
        if let Some(sha) = merge_into_base(repo, number) {
            tracing::debug!(%sha, number, "a human merged a pull request");
        }
    }
}

impl Drop for FakeGitHub {
    fn drop(&mut self) {
        self.accept_loop.abort();
    }
}

/// The repository a bare remote at `origin` stands for, as the daemon derives it from the remote URL: the last two
/// path segments without the `.git` suffix.
fn slug_from_origin(origin: &Path) -> String {
    let name = origin
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("repository");
    let owner = origin
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("owner");
    format!("{owner}/{name}")
}

/// Runs git in the bare repository `origin`; `None` when it fails.
fn git(origin: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(origin)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The commit the branch `branch` has in the remote of `repo`.
fn tip(repo: &Repo, branch: &str) -> String {
    git(&repo.origin, &["rev-parse", &format!("refs/heads/{branch}")]).unwrap_or_default()
}

/// Merges pull request `number` into its base the way a fast-forward does; the new tip of the base, or `None` when the
/// base is not part of the head.
fn merge_into_base(repo: &mut Repo, number: u32) -> Option<String> {
    let (head, base) = {
        let pull = repo.pulls.iter().find(|pull| pull.number == number)?;
        (pull.head.clone(), pull.base.clone())
    };
    let head_sha = tip(repo, &head);
    git(
        &repo.origin,
        &["merge-base", "--is-ancestor", &format!("refs/heads/{base}"), &head_sha],
    )?;
    git(&repo.origin, &["update-ref", &format!("refs/heads/{base}"), &head_sha])?;
    if let Some(pull) = repo.pulls.iter_mut().find(|pull| pull.number == number) {
        pull.merged = true;
        pull.closed = true;
    }
    Some(head_sha)
}

/// A pull request as GitHub writes it.
fn pull_json(repo: &Repo, pull: &Pull) -> Value {
    let head_sha = tip(repo, &pull.head);
    let base_sha = tip(repo, &pull.base);
    json!({
        "number": pull.number,
        "html_url": format!("https://github.example.com/{}/pull/{}", repo.slug, pull.number),
        "node_id": format!("PR_node_{}/{}", repo.slug, pull.number),
        "title": pull.title,
        "body": pull.body,
        "state": if pull.closed { "closed" } else { "open" },
        "draft": pull.draft,
        "merged": pull.merged,
        "merge_commit_sha": pull.merged.then_some(&head_sha),
        "mergeable": true,
        "user": {"login": ACCOUNT},
        "head": {"ref": pull.head, "sha": head_sha, "repo": {"full_name": repo.slug}},
        "base": {"ref": pull.base, "sha": base_sha, "repo": {"full_name": repo.slug}}
    })
}

/// What the fake answers: a status and a JSON body.
struct Answer {
    /// The status.
    status: u16,
    /// The body.
    body: Value,
}

fn ok(body: Value) -> Answer {
    Answer { status: 200, body }
}

fn not_found() -> Answer {
    Answer {
        status: 404,
        body: json!({"message": "Not Found"}),
    }
}

/// The number in the path `.../pulls/<n>` or `.../issues/<n>`, and what follows it.
fn numbered<'a>(path: &'a str, kind: &str, slug: &str) -> Option<(u32, &'a str)> {
    let rest = path.strip_prefix(&format!("/repos/{slug}/{kind}/"))?;
    let (number, tail) = rest.split_once('/').unwrap_or((rest, ""));
    Some((number.parse().ok()?, tail))
}

/// The branch a listing asks for: `head=<owner>:<branch>`, percent-decoded.
fn head_filter(query: &str) -> Option<String> {
    let value = query.split('&').find_map(|pair| pair.strip_prefix("head="))?;
    let (_, branch) = value.split_once(':')?;
    let mut decoded = Vec::new();
    let mut bytes = branch.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hex: Vec<u8> = bytes.by_ref().take(2).collect();
            decoded.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

/// The slug and tail of a `/repos/<owner>/<name>/<tail>` path.
fn repo_path(path: &str) -> Option<(String, &str)> {
    let rest = path.strip_prefix("/repos/")?;
    let mut parts = rest.splitn(3, '/');
    let owner = parts.next()?;
    let name = parts.next()?;
    Some((format!("{owner}/{name}"), parts.next().unwrap_or("")))
}

/// Answers `request` as GitHub would.
fn route(world: &mut World, method: &str, target: &str, body: &str) -> Answer {
    // While GitHub is down, or this call is made to fail, nothing of the world changes: the call is only seen.
    let failing = world
        .failing
        .iter()
        .find(|(failing, path, _)| failing == method && path == target)
        .map(|(_, _, status)| (*status, "Service Unavailable".to_owned()));
    if let Some((status, message)) = world.outage.clone().or(failing) {
        return Answer {
            status,
            body: json!({"message": message}),
        };
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if (method, path) == ("POST", "/graphql") {
        let id = body["variables"]["id"].as_str().unwrap_or_default();
        if let Some(rest) = id.strip_prefix("PR_node_")
            && let Some((slug, number)) = rest.rsplit_once('/')
            && let Ok(number) = number.parse::<u32>()
            && let Some(repo) = world.repos.get_mut(slug)
            && let Some(pull) = repo.pulls.iter_mut().find(|pull| pull.number == number)
        {
            pull.draft = false;
        }
        return ok(json!({"data": {"markPullRequestReadyForReview": {"pullRequest": {"isDraft": false}}}}));
    }
    let Some((slug, tail)) = repo_path(path) else {
        return not_found();
    };
    let Some(repo) = world.repos.get_mut(&slug) else {
        return not_found();
    };
    let tail = format!("/{tail}");
    match (method, tail.as_str()) {
        ("GET", "/pulls") => {
            let wanted = head_filter(query);
            let listed: Vec<Value> = repo
                .pulls
                .iter()
                .filter(|pull| !pull.closed && wanted.as_ref().is_none_or(|head| *head == pull.head))
                .map(|pull| pull_json(repo, pull))
                .collect();
            ok(Value::Array(listed))
        }
        ("POST", "/pulls") => {
            let number = u32::try_from(repo.pulls.len().saturating_add(1)).unwrap_or(u32::MAX);
            let text = |key: &str| body[key].as_str().unwrap_or_default().to_owned();
            repo.pulls.push(Pull {
                number,
                title: text("title"),
                body: text("body"),
                head: text("head"),
                base: text("base"),
                draft: body["draft"].as_bool().unwrap_or(false),
                merged: false,
                closed: false,
            });
            let pull = repo.pulls.last().cloned();
            Answer {
                status: 201,
                body: pull.map_or(Value::Null, |pull| pull_json(repo, &pull)),
            }
        }
        ("PATCH", "/issues/comments/1") => {
            if let Some((_, comment)) = repo
                .comments
                .iter_mut()
                .find(|(_, text)| text.contains("agent-findings"))
            {
                *comment = body["body"].as_str().unwrap().to_owned();
                return ok(
                    json!({"id": 1, "user": {"login": ACCOUNT}, "body": body["body"], "created_at": "2026-11-13T10:00:00Z"}),
                );
            }
            not_found()
        }
        (method, tail) => {
            let full = format!("/repos/{slug}{tail}");
            if let Some((number, rest)) = numbered(&full, "pulls", &slug) {
                return pull_route(repo, method, number, rest, &body);
            }
            if let Some((number, "comments")) = numbered(&full, "issues", &slug)
                && method == "POST"
            {
                repo.comments
                    .push((number, body["body"].as_str().unwrap_or_default().to_owned()));
                return Answer {
                    status: 201,
                    body: json!({"id": 1, "user": {"login": ACCOUNT}, "body": body["body"], "created_at": "2026-11-13T10:00:00Z"}),
                };
            }
            not_found()
        }
    }
}

/// The routes under `/repos/<slug>/pulls/<number>`.
fn pull_route(repo: &mut Repo, method: &str, number: u32, tail: &str, body: &Value) -> Answer {
    let Some(pull) = repo.pulls.iter().find(|pull| pull.number == number).cloned() else {
        return not_found();
    };
    match (method, tail) {
        ("GET", "") => ok(pull_json(repo, &pull)),
        ("PATCH", "") if body.get("state").and_then(Value::as_str) == Some("closed") => {
            if let Some(found) = repo.pulls.iter_mut().find(|found| found.number == number) {
                found.closed = true;
            }
            let updated = repo.pulls.iter().find(|found| found.number == number).cloned();
            ok(updated.map_or(Value::Null, |updated| pull_json(repo, &updated)))
        }
        ("PATCH", "") => {
            if let Some(found) = repo.pulls.iter_mut().find(|found| found.number == number) {
                if let Some(title) = body["title"].as_str() {
                    title.clone_into(&mut found.title);
                }
                if let Some(text) = body["body"].as_str() {
                    text.clone_into(&mut found.body);
                }
            }
            let updated = repo.pulls.iter().find(|found| found.number == number).cloned();
            ok(updated.map_or(Value::Null, |updated| pull_json(repo, &updated)))
        }
        ("POST", "reviews") if repo.review_refusal.is_some() => Answer {
            status: repo.review_refusal.unwrap_or(500),
            body: json!({"message": "Validation Failed"}),
        },
        ("POST", "reviews") => {
            let id = u64::try_from(repo.reviews.len().saturating_add(1)).unwrap_or(u64::MAX);
            let review = json!({
                "id": id,
                "user": {"login": ACCOUNT},
                "body": body["body"],
                "state": "COMMENTED",
                "commit_id": body["commit_id"],
                "submitted_at": "2026-11-13T10:00:00Z",
                "event": body["event"],
            });
            repo.reviews.push((number, review.clone()));
            Answer {
                status: 200,
                body: review,
            }
        }
        ("PUT", "merge") => match repo.merge {
            MergeAnswer::Refuse(status) => Answer {
                status,
                body: json!({"message": "Pull Request is not mergeable"}),
            },
            MergeAnswer::HeadMovedTimes(times) if times > 0 => {
                repo.merge = MergeAnswer::HeadMovedTimes(times.saturating_sub(1));
                Answer {
                    status: 409,
                    body: json!({"message": "Head branch was modified. Review and try the merge again."}),
                }
            }
            MergeAnswer::HeadMovedTimes(_) | MergeAnswer::Allow => match merge_into_base(repo, number) {
                Some(sha) => ok(json!({"sha": sha, "merged": true, "message": "merged"})),
                None => Answer {
                    status: 405,
                    body: json!({"message": "Base branch was modified"}),
                },
            },
        },
        _ => not_found(),
    }
}

async fn accept_loop(listener: TcpListener, world: Arc<Mutex<World>>) {
    let mut connections = JoinSet::new();
    loop {
        let Ok((stream, _peer)) = listener.accept().await else {
            return;
        };
        connections.spawn(serve_connection(stream, Arc::clone(&world)));
    }
}

async fn serve_connection(mut stream: TcpStream, world: Arc<Mutex<World>>) {
    let Some((method, target, body)) = read_request(&mut stream).await else {
        return;
    };
    let hangs = {
        let mut world = world.lock().unwrap_or_else(PoisonError::into_inner);
        world.seen.push(Seen {
            method: method.clone(),
            target: target.clone(),
            body: body.clone(),
        });
        world
            .hanging
            .iter()
            .any(|(hanging, path)| *hanging == method && *path == target)
    };
    if hangs {
        // The request is only seen: the connection stays open until the client closes it or the fake is dropped.
        std::future::pending::<()>().await;
    }
    let answer = {
        let mut world = world.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = route(&mut world, &method, &target, &body);
        // Under the same lock as the answer: no request is answered between the counted call and the failure.
        world.start_armed_failures();
        answer
    };
    let text = answer.body.to_string();
    let wire = format!(
        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        answer.status,
        text.len()
    );
    if stream.write_all(wire.as_bytes()).await.is_ok() {
        // A failed shutdown means the client has gone; there is nobody to tell.
        drop(stream.shutdown().await);
    }
}

/// Reads one request: its method, target and body; `None` when the client closes before it is complete.
async fn read_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let head_end = loop {
        if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(chunk.get(..read)?);
    };
    let head = String::from_utf8_lossy(buffer.get(..head_end)?).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_owned();
    let target = request_line.next()?.to_owned();
    let length: usize = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0);
    let body_start = head_end + 4;
    while buffer.len() < body_start + length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(chunk.get(..read)?);
    }
    let body = String::from_utf8_lossy(buffer.get(body_start..body_start + length)?).into_owned();
    Some((method, target, body))
}
