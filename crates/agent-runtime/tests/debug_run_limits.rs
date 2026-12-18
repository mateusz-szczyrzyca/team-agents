//! Integration tests for `agent debug` `run limits:` summary formatting branches.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_runtime::debug::{DebugArgs, DebugTarget, execute_debug};
    use agent_runtime::store::Home;

    const TASK: &str = "task-20261218-100000-db01";
    const TEAM: &str = "team-20261218-100000-db01";

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
    }

    fn seed_debug_home(dir: &Path, limits_toml: &str) -> Home {
        let home_dir = dir.join("home");
        fs::create_dir_all(&home_dir).expect("mkdir home");
        let home = Home::new(&abs(&home_dir));
        fs::write(home.config_file(), format!("[limits]\n{limits_toml}\n")).expect("write config");
        let secrets = home.secrets_file();
        fs::write(&secrets, "").expect("write secrets");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).expect("chmod secrets");
        }

        let task = TaskId::from_str(TASK).expect("task");
        let repo = RepoName::from_str("demo").expect("repo");
        let member = Member::new(task, Participant::Normal("claude-1".parse().expect("agent")));
        let team = Team::new(
            TeamId::from_str(TEAM).expect("team"),
            repo,
            Timestamp::from_str("2026-12-18T10:00:00Z").expect("ts"),
            MergeMode::Autopilot,
            TaskListText::new("Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n".to_owned()).expect("list"),
            Crew::solo(member).expect("solo"),
        );
        let mut state = State::new();
        state.insert_team(team).expect("insert team");
        fs::write(home.state_file(), state.to_json().expect("state json")).expect("write state");
        home
    }

    async fn run_summary(home: &Home, out_dir: &Path) -> String {
        let mut out = Vec::new();
        let result = execute_debug(
            home,
            DebugArgs {
                target: DebugTarget::Team(TeamId::from_str(TEAM).expect("team")),
                out: Some(out_dir.to_path_buf()),
                stale_minutes: None,
                daemon_log: None,
            },
            None,
            &mut out,
        )
        .await
        .expect("execute_debug");
        fs::read_to_string(&result.summary_path).expect("read SUMMARY.md")
    }

    #[tokio::test]
    async fn debug_summary_reports_applied_status_from_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path(), "run_tasks_max = 32");
        fs::write(
            home.run_limits_status_file(),
            "run limits: tasks=32 (applied: /sys/fs/cgroup/test)\n",
        )
        .expect("write status");

        let summary = run_summary(&home, &dir.path().join("bundle")).await;
        assert!(
            summary.contains("run limits: tasks=32 (applied: /sys/fs/cgroup/test)"),
            "expected applied line in summary:\n{summary}"
        );
    }

    #[tokio::test]
    async fn debug_summary_reports_status_unavailable_when_limits_set_without_status_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path(), "run_tasks_max = 32");

        let summary = run_summary(&home, &dir.path().join("bundle")).await;
        assert!(
            summary.contains("run limits: tasks=32 (status unavailable)"),
            "expected status unavailable line in summary:\n{summary}"
        );
    }

    #[tokio::test]
    async fn debug_summary_reports_unreadable_status_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path(), "run_tasks_max = 32");
        // Make run-limits-status a directory so read_to_string fails with EISDIR.
        fs::create_dir_all(home.run_limits_status_file()).expect("mkdir status path");

        let summary = run_summary(&home, &dir.path().join("bundle")).await;
        assert!(
            summary.contains("run limits: status cannot be read ("),
            "expected unreadable status line in summary:\n{summary}"
        );
    }
}
