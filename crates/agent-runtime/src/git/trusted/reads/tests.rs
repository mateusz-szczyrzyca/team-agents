//! Real Git canaries for the unwired trusted reader.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_core::board_done::Worktree;
use agent_core::config::AbsolutePath;
use agent_core::state::GateTree;

use super::{ReadError, TrustedGitRead};
use crate::git::trusted::{BoundaryError, BoundaryIssue, WorktreeGitIdentity};

/// A real linked worktree with an independently known common and admin directory.
struct Fixture {
    /// Owner of all fixture paths.
    temp: tempfile::TempDir,
    /// Repository containing the common Git directory.
    repo: PathBuf,
    /// Linked task worktree.
    worktree: PathBuf,
    /// Recorded admin directory.
    admin: PathBuf,
    /// Expected HEAD.
    head: agent_core::state::CommitId,
}

fn absolute(path: &Path) -> AbsolutePath {
    path.to_str().unwrap().parse().unwrap()
}

fn git(path: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("/usr/bin/git")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {:?}", output.stderr);
    output.stdout
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--object-format=sha1"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "user.email", "fixture@example.com"]);
        fs::write(repo.join("payload"), b"initial\n").unwrap();
        git(&repo, &["add", "payload"]);
        git(&repo, &["-c", "commit.gpgsign=false", "commit", "-m", "initial"]);
        let worktree = temp.path().join("task");
        git(&repo, &["worktree", "add", "-b", "task", worktree.to_str().unwrap()]);
        let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let admin = repo.join(".git/worktrees/task");
        Self {
            temp,
            repo,
            worktree,
            admin,
            head,
        }
    }

    fn reader(&self, program: &Path) -> TrustedGitRead {
        TrustedGitRead::new(
            WorktreeGitIdentity::new(
                absolute(&self.worktree),
                absolute(&self.admin),
                absolute(&self.repo.join(".git")),
            ),
            absolute(program),
            absolute(self.temp.path()),
        )
    }

    fn canary(&self) -> PathBuf {
        let script = self.temp.path().join("canary-helper");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf invoked >> '{}'\ncat\n",
                self.temp.path().join("executed").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn config(&self, scope: &str, key: &str, value: &str) {
        let file = match scope {
            "local" => self.repo.join(".git/config"),
            "worktree" => {
                git(&self.repo, &["config", "extensions.worktreeConfig", "true"]);
                self.admin.join("config.worktree")
            }
            "include" => {
                let file = self.temp.path().join("included.config");
                git(&self.repo, &["config", "include.path", file.to_str().unwrap()]);
                file
            }
            _ => panic!("unknown configuration scope"),
        };
        git(&self.repo, &["config", "--file", file.to_str().unwrap(), key, value]);
    }
}

async fn configured_helper_is_not_executed(helper: &str) {
    for scope in ["local", "worktree", "include"] {
        let fixture = Fixture::new();
        let script = fixture.canary();
        if helper == "fsmonitor" {
            fixture.config(scope, "core.fsmonitor", script.to_str().unwrap());
        } else {
            let key = format!("filter.name=with-equals.{helper}");
            fixture.config(scope, &key, script.to_str().unwrap());
            fixture.config(scope, "filter.name=with-equals.required", "true");
            fs::write(
                fixture.worktree.join(".gitattributes"),
                b"payload filter=name=with-equals\n",
            )
            .unwrap();
        }
        fs::write(fixture.worktree.join("payload"), b"changed\n").unwrap();

        let result = fixture.reader(Path::new("/usr/bin/git")).inspect().await;

        assert!(
            !fixture.temp.path().join("executed").exists(),
            "executed {helper} from {scope}"
        );
        assert_eq!(
            result.unwrap(),
            Worktree::Out {
                head: fixture.head.clone(),
                tree: GateTree::NotClean
            }
        );
    }
}

#[tokio::test]
async fn restricted_reads_disable_fsmonitor_in_all_config_scopes() {
    configured_helper_is_not_executed("fsmonitor").await;
}

#[tokio::test]
async fn restricted_reads_disable_clean_filters_in_all_config_scopes() {
    configured_helper_is_not_executed("clean").await;
}

#[tokio::test]
async fn restricted_reads_disable_process_filters_in_all_config_scopes() {
    configured_helper_is_not_executed("process").await;
}

#[tokio::test]
async fn redirected_identity_starts_no_git_and_is_rechecked_before_every_read() {
    let fixture = Fixture::new();
    let script = fixture.canary();
    let pointer = fixture.worktree.join(".git");
    fs::write(&pointer, b"gitdir: /redirected\n").unwrap();

    let result = fixture.reader(&script).head().await;

    assert!(!fixture.temp.path().join("executed").exists());
    assert!(
        matches!(result, Err(ReadError::Boundary(BoundaryError::Refused { path, issue: BoundaryIssue::WrongTarget })) if path == pointer)
    );
}

#[tokio::test]
async fn inspection_revalidates_the_binding_between_its_child_processes() {
    let fixture = Fixture::new();
    let script = fixture.temp.path().join("replace-after-head");
    let counter = fixture.temp.path().join("calls");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf x >> '{}'\nprintf 'gitdir: /redirected\\n' > '{}'\nprintf '{}\\n'\n",
            counter.display(),
            fixture.worktree.join(".git").display(),
            fixture.head.as_str()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let result = fixture.reader(&script).inspect().await;

    assert_eq!(fs::read(counter).unwrap(), b"x");
    assert!(matches!(result, Err(ReadError::Boundary(_))));
}

#[tokio::test]
async fn restricted_reads_report_clean_dirty_and_nonexistent_merge_objects_without_fetching() {
    let fixture = Fixture::new();
    let reader = fixture.reader(Path::new("/usr/bin/git"));
    assert_eq!(reader.head().await.unwrap(), fixture.head);
    assert_eq!(
        reader.inspect().await.unwrap(),
        Worktree::Out {
            head: fixture.head.clone(),
            tree: GateTree::Clean
        }
    );
    fs::write(
        fixture.admin.join("MERGE_HEAD"),
        b"1111111111111111111111111111111111111111\n",
    )
    .unwrap();
    assert_eq!(
        reader.inspect().await.unwrap(),
        Worktree::Out {
            head: fixture.head.clone(),
            tree: GateTree::NotClean
        }
    );
    fs::write(fixture.worktree.join(".git"), b"gitdir: /redirected\n").unwrap();
    assert!(matches!(reader.inspect().await, Err(ReadError::Boundary(_))));
}
