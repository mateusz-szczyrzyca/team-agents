//! Unit tests for `agent _board_done_check` worktree discovery.

use std::os::unix::fs::PermissionsExt;

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_runtime::store::Home;

use super::find_worktree;

const MINIMAL_CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["claude-1"]

[repos.team-agents]
base_branch = "main"
gate = ["make", "gate"]
"#;

#[tokio::test]
async fn find_worktree_falls_back_to_configured_repos_when_worktrees_dir_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let root = AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
    let home = Home::new(&root);
    std::fs::write(home.config_file(), MINIMAL_CONFIG).unwrap();
    let task: TaskId = "task-20261209-090000-abcd".parse().unwrap();
    let worktree = home.worktree_dir(&"team-agents".parse().unwrap(), &task);
    std::fs::create_dir_all(&worktree).unwrap();

    // Execute-only on `worktrees/` denies `read_dir` while still allowing traversal to `worktrees/<repo>/<task>`,
    // matching `full` Landlock mode where `worktrees/` is not readable.
    std::fs::set_permissions(home.worktrees_dir(), std::fs::Permissions::from_mode(0o111)).unwrap();

    let found = find_worktree(&home, &task).await;

    // Restore permissions before asserting so tempdir cleanup always succeeds.
    std::fs::set_permissions(home.worktrees_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(found.expect("fallback via agents.toml must succeed"), Some(worktree));
}
