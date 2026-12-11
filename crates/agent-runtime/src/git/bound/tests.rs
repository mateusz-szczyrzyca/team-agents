//! Regression coverage for daemon Git handles bound to recorded worktree paths.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_core::config::AbsolutePath;

use super::trusted::{BoundaryError, BoundaryIssue, WorktreeGitIdentity, WorktreeGitPaths};
use super::{CommitIdentity, Git, GitError, Revision, TreeState};

/// All repositories, payloads and their markers stay inside this temporary directory.
struct Fixture {
    /// Owns the fixture files.
    _temp: tempfile::TempDir,
    /// Independently known common checkout.
    repo: PathBuf,
    /// Task checkout.
    worktree: PathBuf,
    /// Recorded worktree admin directory.
    admin: PathBuf,
    /// Attacker-controlled repository.
    planted: PathBuf,
    /// Evidence that executable configuration ran.
    marker: PathBuf,
    /// Script selected by the planted configuration.
    script: PathBuf,
}

/// Runs Git only for fixture setup, isolated from the host configuration.
fn raw(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .expect("run fixture git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout)
        .expect("git output text")
        .trim()
        .to_owned()
}

fn abs(path: &Path) -> AbsolutePath {
    path.to_str()
        .expect("fixture path text")
        .parse()
        .expect("absolute path")
}

fn commit_identity() -> CommitIdentity {
    CommitIdentity::new("Fixture".to_owned(), "fixture@example.com".to_owned(), None)
}

fn isolated(git: Git) -> Git {
    git.without_ambient_config()
        .with_env("GIT_CONFIG_GLOBAL".parse().expect("env name"), "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM".parse().expect("env name"), "1")
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary directory");
        let root = temp.path().canonicalize().expect("canonical fixture");
        let repo = root.join("repo");
        std::fs::create_dir(&repo).expect("repository directory");
        raw(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("real.txt"), "real tree\n").expect("tracked file");
        raw(&repo, &["add", "real.txt"]);
        raw(&repo, &["commit", "-qm", "Initial"]);
        raw(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let worktree = root.join("task");
        raw(
            &repo,
            &[
                "worktree",
                "add",
                "-qb",
                "task",
                worktree.to_str().expect("worktree path"),
            ],
        );
        let admin = PathBuf::from(raw(&worktree, &["rev-parse", "--absolute-git-dir"]));
        let planted = root.join("planted");
        std::fs::create_dir(&planted).expect("planted directory");
        raw(&planted, &["init", "-q", "-b", "main"]);
        let marker = root.join("executed");
        let script = root.join("fsmonitor");
        std::fs::write(
            &script,
            format!("#!/bin/sh\nprintf executed > '{}'\n", marker.display()),
        )
        .expect("marker script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("executable script");
        raw(
            &planted,
            &["config", "core.fsmonitor", script.to_str().expect("script path")],
        );
        Self {
            _temp: temp,
            repo,
            worktree,
            admin,
            planted,
            marker,
            script,
        }
    }

    fn bound(&self) -> Git {
        isolated(Git::for_worktree(
            WorktreeGitIdentity::from_paths(WorktreeGitPaths {
                worktree: abs(&self.worktree),
                admin: abs(&self.admin),
                common: abs(&self.repo.join(".git")),
            }),
            commit_identity(),
        ))
    }

    fn unbound(&self) -> Git {
        isolated(Git::new(abs(&self.worktree), commit_identity()))
    }

    fn assert_not_executed(&self) {
        assert!(
            !self.marker.try_exists().expect("inspect marker"),
            "untrusted script executed"
        );
    }
}

#[tokio::test]
async fn bound_git_refuses_a_redirected_pointer_before_fsmonitor_runs() {
    let fixture = Fixture::new();
    let git = fixture.bound();
    assert_eq!(git.tree_state().await.expect("initial status"), TreeState::Clean);
    std::fs::write(
        fixture.worktree.join(".git"),
        format!("gitdir: {}\n", fixture.planted.join(".git").display()),
    )
    .expect("redirect pointer");

    let result = git.tree_state().await;

    fixture.assert_not_executed();
    assert!(matches!(
        result,
        Err(GitError::Boundary(BoundaryError::Refused {
            issue: BoundaryIssue::WrongTarget,
            ..
        }))
    ));
}

#[tokio::test]
async fn bound_git_refuses_a_redirected_commondir_before_fsmonitor_runs() {
    let fixture = Fixture::new();
    let git = fixture.bound();
    std::fs::write(
        fixture.admin.join("commondir"),
        fixture.planted.join(".git").as_os_str().as_encoded_bytes(),
    )
    .expect("redirect common directory");

    let result = git.tree_state().await;

    fixture.assert_not_executed();
    assert!(matches!(
        result,
        Err(GitError::Boundary(BoundaryError::Refused {
            path,
            issue: BoundaryIssue::WrongTarget,
        })) if path == fixture.admin.join("commondir")
    ));
}

#[tokio::test]
async fn bound_git_refuses_per_worktree_configuration_before_fsmonitor_runs() {
    let fixture = Fixture::new();
    raw(&fixture.repo, &["config", "extensions.worktreeConfig", "true"]);
    std::fs::write(
        fixture.admin.join("config.worktree"),
        format!("[core]\n\tfsmonitor = {}\n", fixture.script.display()),
    )
    .expect("worktree configuration");

    let result = fixture.bound().tree_state().await;

    fixture.assert_not_executed();
    assert!(matches!(
        result,
        Err(GitError::Boundary(BoundaryError::Refused {
            issue: BoundaryIssue::WorktreeConfig,
            ..
        }))
    ));
}

#[tokio::test]
async fn bound_git_refuses_a_symlink_even_when_it_points_to_the_real_pointer() {
    let fixture = Fixture::new();
    let pointer = fixture.worktree.join(".git");
    let saved = fixture.repo.parent().expect("fixture root").join("real-pointer");
    std::fs::rename(&pointer, &saved).expect("save pointer");
    symlink(&saved, &pointer).expect("symlink pointer");

    let result = fixture.bound().tree_state().await;

    fixture.assert_not_executed();
    assert!(matches!(result, Err(GitError::Boundary(_))));
}

#[tokio::test]
async fn bound_git_preserves_status_revision_commit_and_changed_files() {
    let fixture = Fixture::new();
    let bound = fixture.bound();
    let unbound = fixture.unbound();
    assert_eq!(
        bound.tree_state().await.expect("bound status"),
        unbound.tree_state().await.expect("status")
    );
    assert_eq!(
        bound.rev_parse(&Revision::Head).await.expect("bound head"),
        unbound.rev_parse(&Revision::Head).await.expect("head")
    );
    let path = "żółw.txt".parse().expect("repository path");
    std::fs::write(fixture.worktree.join("żółw.txt"), "new content\n").expect("new file");
    assert_eq!(
        bound.tree_state().await.expect("bound dirty status"),
        unbound.tree_state().await.expect("dirty status")
    );

    let commit = bound
        .commit_paths(&[path], "Add Unicode path")
        .await
        .expect("bound commit");

    assert_eq!(
        commit,
        unbound.rev_parse(&Revision::Head).await.expect("committed head")
    );
    assert_eq!(bound.tree_state().await.expect("clean bound status"), TreeState::Clean);
    let base = "main".parse().expect("base branch");
    let paths = bound.changed_files(&base).await.expect("bound changed files");
    assert_eq!(paths, unbound.changed_files(&base).await.expect("changed files"));
    assert_eq!(
        paths,
        vec![agent_core::decide::findings::RepoPath::parse("żółw.txt").expect("changed path")]
    );
    fixture.assert_not_executed();
}

#[tokio::test]
async fn bound_git_refuses_a_redirected_admin_gitdir() {
    let fixture = Fixture::new();
    let path = fixture.admin.join("gitdir");
    std::fs::write(&path, fixture.planted.join(".git").as_os_str().as_encoded_bytes())
        .expect("redirect reverse pointer");

    let result = fixture.bound().tree_state().await;

    fixture.assert_not_executed();
    assert!(matches!(result, Err(GitError::Boundary(BoundaryError::Refused {
        path: refused, issue: BoundaryIssue::WrongTarget,
    })) if refused == path));
}

#[tokio::test]
async fn bound_git_discards_commit_result_when_a_hook_replaces_admin_metadata() {
    for (name, exit) in [
        ("commondir", 0),
        ("gitdir", 0),
        (".git", 0),
        ("commondir", 1),
        ("gitdir", 1),
        (".git", 1),
    ] {
        let fixture = Fixture::new();
        let path = if name == ".git" {
            fixture.worktree.join(name)
        } else {
            fixture.admin.join(name)
        };
        let hook = fixture.repo.join(".git/hooks/prepare-commit-msg");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nset -eu\ncp '{0}' '{0}.replacement'\nmv '{0}.replacement' '{0}'\nexit {exit}\n",
                path.display()
            ),
        )
        .expect("metadata replacing hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).expect("executable hook");
        std::fs::write(fixture.worktree.join("new.txt"), "new content\n").expect("new file");
        let changed = "new.txt".parse().expect("repository path");

        let result = fixture.bound().commit_paths(&[changed], "Hook replaces metadata").await;

        fixture.assert_not_executed();
        assert!(
            matches!(result, Err(GitError::Boundary(BoundaryError::Refused {
            path: refused, issue: BoundaryIssue::MetadataChanged,
        })) if refused == path),
            "replacement of {name} must refuse the command result"
        );
    }
}

/// Structured fields of the events captured by one test.
type BoundaryEvents = Vec<std::collections::BTreeMap<String, String>>;

/// Captures structured refusal fields without installing a process-global subscriber.
#[derive(Clone, Default)]
struct BoundaryLog {
    /// Events seen by this test's future.
    fields: std::sync::Arc<std::sync::Mutex<BoundaryEvents>>,
}

/// One event's structured values.
#[derive(Default)]
struct BoundaryFields(std::collections::BTreeMap<String, String>);

impl tracing::field::Visit for BoundaryFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().to_owned(),
            format!("{value:?}").trim_matches('"').to_owned(),
        );
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for BoundaryLog {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = BoundaryFields::default();
        event.record(&mut fields);
        self.fields.lock().expect("recording lock").push(fields.0);
    }
}

#[tokio::test]
async fn bound_git_logs_task_worktree_and_changed_file_after_a_command() {
    use tracing_subscriber::layer::SubscriberExt;
    let fixture = Fixture::new();
    let path = fixture.admin.join("commondir");
    let hook = fixture.repo.join(".git/hooks/prepare-commit-msg");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nset -eu\ncp '{0}' '{0}.replacement'\nmv '{0}.replacement' '{0}'\n",
            path.display()
        ),
    )
    .expect("replacement hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).expect("executable hook");
    std::fs::write(fixture.worktree.join("new.txt"), "new content\n").expect("new file");
    let git = fixture.bound();
    let files = ["new.txt".parse().expect("repository path")];
    let recorded = BoundaryLog::default();
    let subscriber = tracing_subscriber::registry().with(recorded.clone());

    let result =
        tracing::instrument::WithSubscriber::with_subscriber(git.commit_paths(&files, "Replace metadata"), subscriber)
            .await;

    fixture.assert_not_executed();
    assert!(
        matches!(&result, Err(GitError::Boundary(BoundaryError::Refused {
        path: refused, issue: BoundaryIssue::MetadataChanged,
    })) if *refused == path),
        "result: {result:?}"
    );
    let events = recorded.fields.lock().expect("recording lock");
    let refusals: Vec<_> = events.iter().filter(|fields| fields.contains_key("issue")).collect();
    assert_eq!(refusals.len(), 1, "one structured refusal must be logged");
    let fields = refusals.first().expect("refusal fields");
    assert_eq!(fields.get("task").map(String::as_str), Some("task"));
    assert_eq!(fields.get("worktree").map(String::as_str), fixture.worktree.to_str());
    assert!(
        fields
            .get("issue")
            .expect("issue field")
            .contains(path.to_str().expect("metadata path"))
    );
}

#[tokio::test]
async fn bound_git_disables_fsmonitor_from_the_real_common_config() {
    let fixture = Fixture::new();
    raw(
        &fixture.repo,
        &[
            "config",
            "core.fsmonitor",
            fixture.script.to_str().expect("script path"),
        ],
    );

    assert_eq!(
        fixture.bound().tree_state().await.expect("bound status"),
        TreeState::Clean
    );
    fixture.assert_not_executed();
    assert_eq!(
        fixture.unbound().tree_state().await.expect("control status"),
        TreeState::Clean
    );
    assert!(fixture.marker.try_exists().expect("control marker"));
}

#[tokio::test]
async fn bound_git_disables_external_diff_from_the_real_common_config() {
    let fixture = Fixture::new();
    raw(
        &fixture.repo,
        &["config", "diff.external", fixture.script.to_str().expect("script path")],
    );
    std::fs::write(fixture.worktree.join("real.txt"), "changed tree\n").expect("modified file");
    // Public diff operations also pass --no-ext-diff; exercise the process boundary directly
    // so that this test specifically demands the bound handle's configuration override.
    let args = [super::arg("diff"), super::arg("--ext-diff"), super::arg("HEAD")];
    let output = fixture.bound().command(&args).output().await.expect("bound diff");
    // An empty external command makes an explicitly requested external diff fail closed.
    assert_eq!(output.status.code(), Some(128));
    fixture.assert_not_executed();
    let control = fixture.unbound().command(&args).output().await.expect("control diff");
    assert!(control.status.success(), "{control:?}");
    assert!(fixture.marker.try_exists().expect("control marker"));
}

#[tokio::test]
async fn bound_git_pins_recorded_paths_over_environment_overrides() {
    let fixture = Fixture::new();
    let planted_common = fixture.planted.join(".git");
    let git = fixture
        .bound()
        .with_env(
            "GIT_DIR".parse().expect("env name"),
            planted_common.to_str().expect("path"),
        )
        .with_env(
            "GIT_WORK_TREE".parse().expect("env name"),
            fixture.planted.to_str().expect("path"),
        )
        .with_env(
            "GIT_COMMON_DIR".parse().expect("env name"),
            planted_common.to_str().expect("path"),
        );

    assert_eq!(git.git_dir().await.expect("git dir"), fixture.admin);
    assert_eq!(git.toplevel().await.expect("worktree"), abs(&fixture.worktree));
    assert_eq!(git.common_dir().await.expect("common dir"), fixture.repo.join(".git"));
    assert_eq!(git.tree_state().await.expect("status"), TreeState::Clean);
    fixture.assert_not_executed();
}

#[tokio::test]
async fn bound_git_refuses_a_dangling_worktree_config_symlink() {
    let fixture = Fixture::new();
    let path = fixture.admin.join("config.worktree");
    symlink(fixture.admin.join("missing-config"), &path).expect("dangling config symlink");

    let result = fixture.bound().tree_state().await;

    assert!(
        matches!(result, Err(GitError::Boundary(BoundaryError::Refused { path: actual, issue: BoundaryIssue::WorktreeConfig })) if actual == path)
    );
    fixture.assert_not_executed();
}

#[tokio::test]
async fn bound_git_rejects_malformed_and_oversized_admin_pointers() {
    for name in ["commondir", "gitdir"] {
        for (contents, expected) in [
            (Vec::new(), BoundaryIssue::InvalidPointer),
            (b"bad\0path".to_vec(), BoundaryIssue::InvalidPointer),
            (b"one\ntwo\n".to_vec(), BoundaryIssue::InvalidPointer),
            (vec![b'x'; 4097], BoundaryIssue::TooLarge),
        ] {
            let fixture = Fixture::new();
            let path = fixture.admin.join(name);
            std::fs::write(&path, contents).expect("invalid pointer");

            let result = fixture.bound().tree_state().await;

            assert!(
                matches!(result, Err(GitError::Boundary(BoundaryError::Refused { path: actual, issue })) if actual == path && issue == expected),
                "{name}: expected {expected:?}"
            );
            fixture.assert_not_executed();
        }
    }
}

#[tokio::test]
async fn bound_git_refuses_non_regular_admin_pointers() {
    for name in ["commondir", "gitdir"] {
        let fixture = Fixture::new();
        let path = fixture.admin.join(name);
        std::fs::remove_file(&path).expect("remove pointer");
        std::fs::create_dir(&path).expect("directory pointer");

        let result = fixture.bound().tree_state().await;

        assert!(
            matches!(result, Err(GitError::Boundary(BoundaryError::Refused { path: actual, issue: BoundaryIssue::NotRegular })) if actual == path)
        );
        fixture.assert_not_executed();
    }
}

#[tokio::test]
async fn bound_git_reports_the_no_follow_error_for_each_pointer_symlink() {
    for name in [".git", "commondir", "gitdir"] {
        let fixture = Fixture::new();
        let pointer = if name == ".git" {
            fixture.worktree.join(name)
        } else {
            fixture.admin.join(name)
        };
        let saved = fixture.worktree.parent().expect("fixture root").join("saved-pointer");
        std::fs::rename(&pointer, &saved).expect("save pointer");
        symlink(&saved, &pointer).expect("pointer symlink");

        let result = fixture.bound().tree_state().await;

        assert!(
            matches!(result, Err(GitError::Boundary(BoundaryError::Inspect { path, source })) if path == pointer && matches!(source.raw_os_error(), Some(20 | 40)))
        );
        fixture.assert_not_executed();
    }
}
