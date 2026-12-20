//! Integration tests for `agent debug` copying the repository rules files raw into its bundle.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::ids::{TaskId, TeamId};
    use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
    use agent_runtime::debug::{DebugArgs, DebugTarget, execute_debug};
    use agent_runtime::store::Home;

    const TASK: &str = "task-20261220-100000-db01";
    const TEAM: &str = "team-20261220-100000-db01";

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
    }

    fn seed_debug_home(dir: &Path) -> Home {
        let home_dir = dir.join("home");
        fs::create_dir_all(&home_dir).expect("mkdir home");
        let home = Home::new(&abs(&home_dir));
        fs::write(
            home.config_file(),
            "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
        )
        .expect("write config");
        let secrets = home.secrets_file();
        fs::write(&secrets, "").expect("write secrets");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).expect("chmod secrets");
        }
        let task = TaskId::from_str(TASK).expect("task");
        let member = Member::new(task, Participant::Normal("claude-1".parse().expect("agent")));
        let team = Team::new(
            TeamId::from_str(TEAM).expect("team"),
            "example".parse().expect("repo"),
            Timestamp::from_str("2026-12-20T10:00:00Z").expect("ts"),
            MergeMode::Autopilot,
            TaskListText::new("Build it.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n".to_owned()).expect("list"),
            Crew::solo(member).expect("solo"),
        );
        let mut state = State::new();
        state.insert_team(team).expect("insert team");
        fs::write(home.state_file(), state.to_json().expect("state json")).expect("write state");
        home
    }

    async fn run_debug(home: &Home, out_dir: &Path) -> agent_runtime::debug::DebugResult {
        execute_debug(
            home,
            DebugArgs {
                target: DebugTarget::Team(TeamId::from_str(TEAM).expect("team")),
                out: Some(out_dir.to_path_buf()),
                stale_minutes: None,
                daemon_log: None,
            },
            None,
            &mut Vec::new(),
        )
        .await
        .expect("execute_debug")
    }

    #[tokio::test]
    async fn debug_copies_every_rules_toml_file_raw_and_ignores_other_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path());
        let rules = home.rules_dir();
        fs::create_dir_all(&rules).expect("mkdir rules");
        let a = "# café\n[limits]\nround_minutes = 30\n";
        let b = "[repo]\ngate = [\"make\", \"gate\"]\n";
        fs::write(rules.join("a.toml"), a).expect("write a");
        fs::write(rules.join("b.toml"), b).expect("write b");
        fs::write(rules.join("notes.txt"), "not a rules file\n").expect("write notes");

        let result = run_debug(&home, &dir.path().join("bundle")).await;

        assert_eq!(
            fs::read_to_string(result.bundle_dir.join("rules").join("a.toml")).expect("copied a"),
            a
        );
        assert_eq!(
            fs::read_to_string(result.bundle_dir.join("rules").join("b.toml")).expect("copied b"),
            b
        );
        assert!(!result.bundle_dir.join("rules").join("notes.txt").exists());
    }

    #[tokio::test]
    async fn debug_without_a_rules_directory_writes_no_rules_artifacts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path());

        let result = run_debug(&home, &dir.path().join("bundle")).await;

        assert!(!result.bundle_dir.join("rules").exists());
    }

    #[tokio::test]
    async fn debug_reports_an_unreadable_rules_file_as_unreadable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path());
        let rules = home.rules_dir();
        fs::create_dir_all(&rules).expect("mkdir rules");
        fs::write(rules.join("a.toml"), [0xff, 0xfe]).expect("write invalid utf8");

        let result = run_debug(&home, &dir.path().join("bundle")).await;
        let summary = fs::read_to_string(result.summary_path).expect("read SUMMARY.md");
        let daemon_section = summary
            .split("## Daemon and Versions")
            .nth(1)
            .expect("daemon section")
            .split("\n## ")
            .next()
            .expect("daemon section body");

        assert!(
            daemon_section.contains("Could not read rules configuration"),
            "{daemon_section}"
        );
        assert!(!result.bundle_dir.join("rules").join("a.toml").exists());
    }

    #[tokio::test]
    async fn debug_keeps_a_readable_rules_file_when_another_is_unreadable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = seed_debug_home(dir.path());
        let rules = home.rules_dir();
        fs::create_dir_all(&rules).expect("mkdir rules");
        let valid = "[limits]\nround_minutes = 30\n";
        fs::write(rules.join("a.toml"), valid).expect("write a");
        fs::write(rules.join("z.toml"), [0xff, 0xfe]).expect("write invalid z");

        let result = run_debug(&home, &dir.path().join("bundle")).await;
        let summary = fs::read_to_string(result.summary_path).expect("read SUMMARY.md");
        let daemon_section = summary
            .split("## Daemon and Versions")
            .nth(1)
            .expect("daemon section")
            .split("\n## ")
            .next()
            .expect("daemon section body");

        assert_eq!(
            fs::read_to_string(result.bundle_dir.join("rules").join("a.toml")).expect("copied a"),
            valid
        );
        assert!(!result.bundle_dir.join("rules").join("z.toml").exists());
        assert!(
            daemon_section.contains("Could not read rules configuration rules/z.toml"),
            "{daemon_section}"
        );
    }
}
