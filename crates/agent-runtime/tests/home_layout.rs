//! The places of the daemon's home that item 6.1 adds: the socket, the settings files, the prompts, the worktrees and
//! the questions files. Each is derived from the root and validated IDs, so no input can name a place outside it.

#[cfg(test)]
mod home_layout {
    use std::num::NonZeroU32;
    use std::path::PathBuf;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, RepoName};
    use agent_core::ids::TaskId;
    use agent_runtime::store::Home;

    fn home() -> Home {
        Home::new(&AbsolutePath::from_str("/srv/agents-home").unwrap())
    }

    fn task() -> TaskId {
        "task-20261111-153601-k3x9".parse().unwrap()
    }

    #[test]
    fn the_socket_and_the_settings_files_are_in_the_root() {
        let home = home();

        assert_eq!(home.socket_file(), PathBuf::from("/srv/agents-home/agent.sock"));
        assert_eq!(home.config_file(), PathBuf::from("/srv/agents-home/agents.toml"));
        assert_eq!(home.secrets_file(), PathBuf::from("/srv/agents-home/secrets.toml"));
        assert_eq!(home.prompts_dir(), PathBuf::from("/srv/agents-home/prompts"));
    }

    #[test]
    fn the_run_config_directory_and_its_agents_toml_lie_in_the_root() {
        let home = home();

        assert_eq!(home.run_config_dir(), PathBuf::from("/srv/agents-home/run-config"));
        assert_eq!(
            home.run_config_file(),
            PathBuf::from("/srv/agents-home/run-config/agents.toml")
        );
    }

    #[test]
    fn a_worktree_is_one_directory_of_its_task_under_its_repository() {
        let repo = RepoName::from_str("team-agents").unwrap();

        assert_eq!(
            home().worktree_dir(&repo, &task()),
            PathBuf::from("/srv/agents-home/worktrees/team-agents/task-20261111-153601-k3x9")
        );
    }

    #[test]
    fn a_questions_file_is_numbered_by_its_round_in_the_directory_of_its_task() {
        let number = NonZeroU32::new(3).unwrap();

        assert_eq!(
            home().questions_file(&task(), number),
            PathBuf::from("/srv/agents-home/records/task-20261111-153601-k3x9/questions-3.md")
        );
    }

    // The human's copy of a round's questions now lies in `records/<task>/`, not in the task's directory.
    #[test]
    fn the_questions_file_of_a_round_lies_in_the_task_directory() {
        let home = home();
        let file = home.questions_file(&task(), NonZeroU32::new(1).unwrap());

        assert_eq!(file.parent(), Some(home.records_dir(&task()).as_path()));
    }

    #[test]
    fn the_questions_files_of_a_task_are_paths_by_place_and_number() {
        let home = home();
        let number = NonZeroU32::new(2).unwrap();
        let cases = [
            (
                "the copy the human answers",
                home.questions_file(&task(), number),
                "/srv/agents-home/records/task-20261111-153601-k3x9/questions-2.md",
            ),
            (
                "the run's own file",
                home.run_questions_file(&task(), number),
                "/srv/agents-home/tasks/task-20261111-153601-k3x9/questions-2.md",
            ),
        ];

        for (what, actual, expected) in cases {
            assert_eq!(actual, PathBuf::from(expected), "{what}");
        }
    }
}
