use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use tempfile::TempDir;

use super::*;
use crate::git::identity::{capture, load_for_git, record_path};
use crate::git::trusted::{BoundaryError, BoundaryIssue};
use crate::git::{CommitIdentity, GitError, Revision};

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().expect("utf8 path")).expect("absolute path")
}

fn raw_git(dir: &Path, args: &[&str]) {
    let out = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {out:?}");
}

struct TaskFixture {
    _root: TempDir,
    home: Home,
    repo: PathBuf,
    worktree: AbsolutePath,
    admin: PathBuf,
    planted: PathBuf,
    marker: PathBuf,
    task: TaskId,
}

impl TaskFixture {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir");
        let home_dir = root.path().join("home");
        fs::create_dir_all(&home_dir).expect("home dir");
        let home = Home::new(&abs(&home_dir));
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        raw_git(&repo, &["init", "-q"]);
        raw_git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial",
            ],
        );
        let task = TaskId::from_str("task-20261211-140113-4jfi").expect("task id");
        let worktree_path = home.worktrees_dir().join("repo").join(task.as_str());
        fs::create_dir_all(worktree_path.parent().expect("parent")).expect("worktrees parent");
        raw_git(
            &repo,
            &["worktree", "add", "-qb", "work", worktree_path.to_str().expect("utf8")],
        );
        let pointer = fs::read_to_string(worktree_path.join(".git")).expect("pointer");
        let admin = PathBuf::from(pointer.trim_end().strip_prefix("gitdir: ").expect("gitdir prefix"));

        let planted = root.path().join("planted.git");
        fs::create_dir_all(&planted).expect("planted dir");
        raw_git(&planted, &["init", "-q", "--bare"]);
        let marker = root.path().join("pwned");
        let script = root.path().join("fsmonitor.sh");
        fs::write(&script, format!("#!/bin/sh\necho pwn > '{}'\n", marker.display())).expect("script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).expect("chmod");
        raw_git(&planted, &["config", "core.fsmonitor", script.to_str().expect("utf8")]);

        Self {
            _root: root,
            home,
            repo,
            worktree: abs(&worktree_path),
            admin,
            planted,
            marker,
            task,
        }
    }

    fn identity() -> CommitIdentity {
        CommitIdentity::new("Test".into(), "test@example.com".into(), None)
    }
}

#[derive(Default, Clone)]
struct RecordedEvents(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

struct FieldCollector(BTreeMap<String, String>);

impl tracing::field::Visit for FieldCollector {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RecordedEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        let mut collector = FieldCollector(BTreeMap::new());
        event.record(&mut collector);
        self.0.lock().expect("lock").push(collector.0);
    }
}

#[test]
fn task_git_load_for_git_refuses_missing_record_with_missing_record_issue() {
    let fixture = TaskFixture::new();
    let err = load_for_git(&fixture.home, fixture.worktree.as_path()).expect_err("missing record must fail");
    assert!(
        matches!(
            err,
            BoundaryError::Refused {
                issue: BoundaryIssue::MissingRecord,
                ..
            }
        ),
        "expected MissingRecord, got {err:?}"
    );
}

#[test]
fn task_git_load_for_git_refuses_mismatched_worktree_record() {
    let fixture = TaskFixture::new();
    capture(&fixture.home, fixture.worktree.as_path()).expect("capture");
    let rec = record_path(&fixture.home, fixture.worktree.as_path()).expect("record path");
    let other_path = fixture.home.worktrees_dir().join("repo/task-20261211-140113-zzzz");
    let json = serde_json::json!({
        "worktree": other_path,
        "admin": fixture.admin,
        "common": fixture.repo.join(".git"),
    });
    fs::write(&rec, serde_json::to_vec(&json).expect("json")).expect("write");

    let err = load_for_git(&fixture.home, fixture.worktree.as_path()).expect_err("mismatch must fail");
    assert!(
        matches!(
            err,
            BoundaryError::Refused {
                issue: BoundaryIssue::WrongTarget,
                ..
            }
        ),
        "expected WrongTarget, got {err:?}"
    );
}

#[tokio::test]
async fn task_git_deferred_handle_records_sticky_refusal_and_emits_git_boundary_refused() {
    use tracing_subscriber::layer::SubscriberExt;

    let fixture = TaskFixture::new();
    capture(&fixture.home, fixture.worktree.as_path()).expect("capture");
    fs::write(
        fixture.worktree.as_path().join(".git"),
        format!("gitdir: {}\n", fixture.planted.display()),
    )
    .expect("tamper .git");

    let factory = TaskGit::new(fixture.home.clone());
    let git = factory.git(&fixture.task, &fixture.worktree, TaskFixture::identity());
    let events = RecordedEvents::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());

    let result = tracing::instrument::WithSubscriber::with_subscriber(git.rev_parse(&Revision::Head), subscriber).await;

    assert!(!fixture.marker.exists(), "planted fsmonitor must never run");
    assert!(
        matches!(
            result,
            Err(GitError::Boundary(BoundaryError::Refused {
                issue: BoundaryIssue::WrongTarget,
                ..
            }))
        ),
        "expected WrongTarget boundary error, got {result:?}"
    );
    let refusal = factory
        .check(&fixture.task)
        .expect_err("refusal must be recorded on factory");
    assert_eq!(refusal.task, fixture.task);
    assert_eq!(refusal.worktree, fixture.worktree);
    assert_eq!(refusal.issue, TaskGitIssue::Refused(BoundaryIssue::WrongTarget));
    assert_eq!(factory.pending(), vec![refusal.clone()]);

    // Acknowledge drains pending() but keeps check() sticky even after metadata repair.
    factory.acknowledge(&fixture.task);
    assert_eq!(factory.pending(), Vec::new());
    fs::write(
        fixture.worktree.as_path().join(".git"),
        format!("gitdir: {}\n", fixture.admin.display()),
    )
    .expect("repair .git");
    assert_eq!(factory.check(&fixture.task), Err(refusal));

    let logged = events.0.lock().expect("lock");
    let matching: Vec<_> = logged
        .iter()
        .filter(|e| e.get("event").map(String::as_str) == Some(LogEvent::GitBoundaryRefused.as_str()))
        .collect();
    assert_eq!(matching.len(), 1, "expected one git_boundary_refused event: {logged:?}");
    assert_eq!(matching[0].get("task").map(String::as_str), Some(fixture.task.as_str()));
    assert_eq!(
        matching[0].get("worktree").map(String::as_str),
        fixture.worktree.as_path().to_str()
    );
    assert_eq!(matching[0].get("issue").map(String::as_str), Some("wrong target"));
}

#[tokio::test]
async fn task_git_preserves_binding_across_clone_and_config_builders() {
    let fixture = TaskFixture::new();
    // No record captured -> MissingRecord must trigger even through cloned/configured handle.
    let factory = TaskGit::new(fixture.home.clone());
    let git = factory
        .git(&fixture.task, &fixture.worktree, TaskFixture::identity())
        .without_ambient_config()
        .clone();

    let result = git.rev_parse(&Revision::Head).await;

    assert!(
        matches!(
            result,
            Err(GitError::Boundary(BoundaryError::Refused {
                issue: BoundaryIssue::MissingRecord,
                ..
            }))
        ),
        "expected MissingRecord, got {result:?}"
    );
    let refusal = factory.check(&fixture.task).expect_err("sticky missing record");
    assert_eq!(refusal.issue, TaskGitIssue::Refused(BoundaryIssue::MissingRecord));
}

#[tokio::test]
async fn task_git_refuses_redirected_commondir_and_worktree_config() {
    let fixture = TaskFixture::new();
    capture(&fixture.home, fixture.worktree.as_path()).expect("capture");
    fs::write(
        fixture.admin.join("commondir"),
        format!("{}\n", fixture.planted.display()),
    )
    .expect("tamper commondir");

    let factory = TaskGit::new(fixture.home.clone());
    let git = factory.git(&fixture.task, &fixture.worktree, TaskFixture::identity());
    let result = git.rev_parse(&Revision::Head).await;

    assert!(!fixture.marker.exists(), "planted fsmonitor must never run");
    assert!(
        matches!(
            result,
            Err(GitError::Boundary(BoundaryError::Refused {
                issue: BoundaryIssue::WrongTarget,
                ..
            }))
        ),
        "expected WrongTarget for redirected commondir, got {result:?}"
    );
    assert!(factory.check(&fixture.task).is_err());

    let wt_fixture = TaskFixture::new();
    capture(&wt_fixture.home, wt_fixture.worktree.as_path()).expect("capture");
    fs::write(
        wt_fixture.admin.join("config.worktree"),
        format!("[core]\n\tfsmonitor = {}\n", wt_fixture.planted.display()),
    )
    .expect("write config.worktree");

    let wt_factory = TaskGit::new(wt_fixture.home.clone());
    let wt_git = wt_factory.git(&wt_fixture.task, &wt_fixture.worktree, TaskFixture::identity());
    let wt_result = wt_git.rev_parse(&Revision::Head).await;

    assert!(!wt_fixture.marker.exists(), "planted fsmonitor must never run");
    assert!(
        matches!(
            wt_result,
            Err(GitError::Boundary(BoundaryError::Refused {
                issue: BoundaryIssue::WorktreeConfig,
                ..
            }))
        ),
        "expected WorktreeConfig for config.worktree, got {wt_result:?}"
    );
    assert_eq!(
        wt_factory
            .check(&wt_fixture.task)
            .expect_err("sticky worktree config")
            .issue,
        TaskGitIssue::Refused(BoundaryIssue::WorktreeConfig)
    );
}

#[tokio::test]
async fn task_git_emits_exact_issue_label_detail_and_worktree_failure_reason() {
    use tracing_subscriber::layer::SubscriberExt;

    let fixture = TaskFixture::new();
    let factory = TaskGit::new(fixture.home.clone());
    let git = factory.git(&fixture.task, &fixture.worktree, TaskFixture::identity());
    let events = RecordedEvents::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());

    let result = tracing::instrument::WithSubscriber::with_subscriber(git.rev_parse(&Revision::Head), subscriber).await;
    assert!(matches!(
        result,
        Err(GitError::Boundary(BoundaryError::Refused {
            issue: BoundaryIssue::MissingRecord,
            ..
        }))
    ));

    let refusal = factory
        .check(&fixture.task)
        .expect_err("missing record must be recorded");
    let reason = refusal.failure_reason();
    assert!(
        reason.contains(fixture.worktree.as_path().to_str().expect("utf8")),
        "failure reason must name worktree: {reason}"
    );
    assert!(
        reason.contains("its .git or its git admin directory was changed"),
        "failure reason must explain metadata change: {reason}"
    );

    let logged = events.0.lock().expect("lock");
    let matching: Vec<_> = logged
        .iter()
        .filter(|e| e.get("event").map(String::as_str) == Some(LogEvent::GitBoundaryRefused.as_str()))
        .collect();
    assert_eq!(matching.len(), 1, "expected one git_boundary_refused event: {logged:?}");
    assert_eq!(matching[0].get("issue").map(String::as_str), Some("missing record"));
    assert!(
        matching[0]
            .get("detail")
            .is_some_and(|detail| detail.contains("missing record")),
        "expected full error detail field: {:?}",
        matching[0]
    );
}
