//! A merge in the run of a team that publishes every item from its own branch: the `commit-msg` hook of the run's
//! directory refuses a merge that brings in a commit no part of `origin/<base>` may have, leaves the merge in
//! progress with the refusal in front of the agent, and leaves the refusal in the run's directory, where the daemon
//! reads it for the log event of the run's end.

#[cfg(test)]
mod guard_merge_process {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, PublicationMode};
    use agent_runtime::commit_guard::hooks::install_hooks;
    use agent_runtime::git::{CommitIdentity, Git};

    /// The name of the task whose worktree the merges happen in.
    const TASK: &str = "task-20261121-190924-k3x9";

    /// The name of the run whose directory the refusal is left in.
    const RUN: &str = "run-20261112-100001-r1r1";

    /// The stderr git printed, as text.
    fn stderr(output: &Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// Runs `git` in `dir` under the home `home` with the hooks `hooks`; `publication` is the value given to
    /// `AGENT_PUBLICATION`, and no variable is set for `None` — the guard then judges a merge as it judges today.
    fn git_in(dir: &Path, home: &Path, hooks: Option<&Path>, publication: Option<&str>, args: &[&str]) -> Output {
        let mut command = Command::new("git");
        command.args(["-c", "commit.gpgsign=false"]);
        if let Some(hooks) = hooks {
            command.arg("-c").arg(format!("core.hooksPath={}", hooks.display()));
        }
        command
            .args(args)
            .current_dir(dir)
            .env("AGENTS_HOME", home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            // A mode the test process inherited must not reach the hook: only `publication` decides.
            .env_remove(PublicationMode::ENVIRONMENT_VARIABLE);
        if let Some(mode) = publication {
            command.env(PublicationMode::ENVIRONMENT_VARIABLE, mode);
        }
        command.output().unwrap()
    }

    /// A home with a repository `example`, the worktree of a task of it on its own branch, and the hooks of one run of
    /// it in that run's directory: the setup of a per-item team's run, without the daemon.
    struct Scenario {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        worktree: PathBuf,
        hooks: PathBuf,
        run_dir: PathBuf,
    }

    impl Scenario {
        async fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let home = root.join("home");
            std::fs::create_dir(&home).unwrap();
            let config = "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [repos.example.checks]\ntest_paths = [\"tests/\"]\n";
            std::fs::write(home.join("agents.toml"), config).unwrap();
            std::os::unix::fs::symlink(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
                home.join("prompts"),
            )
            .unwrap();
            let repo = root.join("example");
            std::fs::create_dir(&repo).unwrap();
            let run = |dir: &Path, args: &[&str]| {
                let output = git_in(dir, &home, None, None, args);
                assert!(output.status.success(), "{args:?}: {}", stderr(&output));
            };
            run(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("README.md"), "readme\n").unwrap();
            run(&repo, &["add", "-A"]);
            run(&repo, &["commit", "-q", "-m", "Start"]);
            run(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
            // The branch of the other item: one commit that is no part of `origin/main`.
            run(&repo, &["checkout", "-q", "-b", "other"]);
            std::fs::write(repo.join("other.txt"), "another item\n").unwrap();
            run(&repo, &["add", "-A"]);
            run(&repo, &["commit", "-q", "-m", "The work of the other item"]);
            run(&repo, &["checkout", "-q", "main"]);
            let worktree = home.join("worktrees/example").join(TASK);
            std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
            run(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "feature",
                    worktree.to_str().unwrap(),
                    "main",
                ],
            );
            let git = Git::new(
                AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap(),
                CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
            );
            let run_dir = home.join("tasks").join(TASK).join("runs").join(RUN);
            let hooks = install_hooks(&git, &run_dir.join("hooks"), Path::new(env!("CARGO_BIN_EXE_agent")))
                .await
                .unwrap();
            Self {
                _tmp: tmp,
                home,
                repo,
                worktree,
                hooks,
                run_dir,
            }
        }

        /// The git of the run: its hooks, and the publication mode of a team that gives every item its own branch.
        fn per_item(&self, args: &[&str]) -> Output {
            git_in(
                &self.worktree,
                &self.home,
                Some(&self.hooks),
                Some(PublicationMode::PER_ITEM_VALUE),
                args,
            )
        }

        /// The git of the worktree with the given hooks and the publication mode of a team that gives every item its own
        /// branch: `hooks` decides which `commit-msg` hook runs and which directory that hook names.
        fn with_hooks(&self, hooks: &Path, args: &[&str]) -> Output {
            git_in(
                &self.worktree,
                &self.home,
                Some(hooks),
                Some(PublicationMode::PER_ITEM_VALUE),
                args,
            )
        }

        /// Hooks installed outside every run directory of this home: what a direct call of the command has to work
        /// with, and what a hook of an older daemon names when it does not pass a run directory.
        async fn outside_hooks(&self) -> PathBuf {
            let git = Git::new(
                AbsolutePath::from_str(self.worktree.to_str().unwrap()).unwrap(),
                CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
            );
            install_hooks(&git, &self.home.join("outside"), Path::new(env!("CARGO_BIN_EXE_agent")))
                .await
                .unwrap()
        }

        /// The git of the worktree with the hooks of the run but no publication mode told: an integration run, or a run
        /// of a daemon that knows no team that gives each item its own branch.
        fn without_mode(&self, args: &[&str]) -> Output {
            git_in(&self.worktree, &self.home, Some(&self.hooks), None, args)
        }

        /// The git of the repository itself, without the hooks or the environment of a run.
        fn in_repo(&self, args: &[&str]) -> Output {
            git_in(&self.repo, &self.home, None, None, args)
        }

        /// Whether the worktree still has a merge in progress.
        fn merging(&self) -> bool {
            let output = self.per_item(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]);
            output.status.success()
        }

        /// The commit the merge in progress brings in.
        fn merged(&self) -> String {
            let output = self.per_item(&["rev-parse", "MERGE_HEAD"]);
            assert!(output.status.success(), "{}", stderr(&output));
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }
    }

    // R5: with the variable, `git merge other-branch` is refused and the tree is left in the merge state; the refusal
    // carries the merged commit into the run's directory for the daemon's `commit_refused_foreign_merge` event.
    #[tokio::test]
    async fn a_refused_foreign_merge_is_noted_in_the_run_directory() {
        let scenario = Scenario::new().await;
        // A commit of its own: without one `git merge` only fast-forwards, and no commit is judged.
        std::fs::write(scenario.worktree.join("feature.txt"), "mine\n").unwrap();
        let staged = scenario.per_item(&["add", "-A"]);
        assert!(staged.status.success(), "{}", stderr(&staged));
        let made = scenario.per_item(&["commit", "-q", "-m", "Add my feature"]);
        assert!(made.status.success(), "{}", stderr(&made));

        let output = scenario.per_item(&["merge", "-q", "other"]);

        assert!(
            !output.status.success(),
            "the foreign merge must be refused: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("Another item's work is published in its own pull request"),
            "the refusal must tell why: {}",
            stderr(&output)
        );
        assert!(
            scenario.merging(),
            "the tree stays in the merge state, where the agent can abort it"
        );
        let note = std::fs::read_to_string(scenario.run_dir.join("commit-refused-foreign-merge"))
            .expect("the refusal must be left in the run directory");
        assert_eq!(note, format!("{} main\n", scenario.merged()));
    }

    // R5: with the variable, `git merge origin/main` is made: every commit it brings in is an ancestor of the base.
    #[tokio::test]
    async fn a_merge_of_origin_main_is_made_in_a_per_item_run() {
        let scenario = Scenario::new().await;
        // A commit of this item's branch, so that `origin/main` cannot fast-forward past it.
        std::fs::write(scenario.worktree.join("feature.txt"), "mine\n").unwrap();
        let staged = scenario.per_item(&["add", "-A"]);
        assert!(staged.status.success(), "{}", stderr(&staged));
        let made = scenario.per_item(&["commit", "-q", "-m", "Add my feature"]);
        assert!(made.status.success(), "{}", stderr(&made));
        // The base moves on, and the remote tip moves with it.
        std::fs::write(scenario.repo.join("base.txt"), "from the base\n").unwrap();
        let add_base = scenario.in_repo(&["add", "-A"]);
        assert!(add_base.status.success(), "{}", stderr(&add_base));
        let base = scenario.in_repo(&["commit", "-q", "-m", "The base moves on"]);
        assert!(base.status.success(), "{}", stderr(&base));
        let moved = scenario.in_repo(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert!(moved.status.success(), "{}", stderr(&moved));

        let output = scenario.per_item(&["merge", "-q", "origin/main"]);

        assert!(output.status.success(), "{}", stderr(&output));
        assert!(!scenario.merging(), "the merge must have been committed");
        let parents = scenario.per_item(&["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(
            String::from_utf8(parents.stdout).unwrap().split_whitespace().count(),
            3,
            "the new head has two parents: the merge brought the base into the branch of the item"
        );
        assert!(
            !scenario.run_dir.join("commit-refused-foreign-merge").exists(),
            "a merge the guard allows leaves no refusal"
        );
    }

    // R5: without the variable, both merges are made: a guard that is told no per-item mode judges a merge as it
    // does today.
    #[tokio::test]
    async fn both_merges_are_made_without_the_publication_mode() {
        let scenario = Scenario::new().await;
        std::fs::write(scenario.worktree.join("feature.txt"), "mine\n").unwrap();
        let staged = scenario.without_mode(&["add", "-A"]);
        assert!(staged.status.success(), "{}", stderr(&staged));
        let made = scenario.without_mode(&["commit", "-q", "-m", "Add my feature"]);
        assert!(made.status.success(), "{}", stderr(&made));

        let foreign = scenario.without_mode(&["merge", "-q", "other"]);
        assert!(
            foreign.status.success(),
            "the foreign merge is made: {}",
            stderr(&foreign)
        );
        assert!(!scenario.merging(), "the merge must have been committed");

        // The base moves on, and its merge is made too.
        std::fs::write(scenario.repo.join("base.txt"), "from the base\n").unwrap();
        let add_base = scenario.in_repo(&["add", "-A"]);
        assert!(add_base.status.success(), "{}", stderr(&add_base));
        let base = scenario.in_repo(&["commit", "-q", "-m", "The base moves on"]);
        assert!(base.status.success(), "{}", stderr(&base));
        let moved = scenario.in_repo(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert!(moved.status.success(), "{}", stderr(&moved));

        let output = scenario.without_mode(&["merge", "-q", "origin/main"]);
        assert!(
            output.status.success(),
            "the merge of the base is made: {}",
            stderr(&output)
        );
        assert!(
            !scenario.run_dir.join("commit-refused-foreign-merge").exists(),
            "no merge was refused, so nothing is noted"
        );
    }

    // A refusal is never lost: a hook that names no run directory of this home still refuses with exit 86 and the
    // text R6 asks for, and says in the same text that the refusal cannot be noted — there is no run to note it in.
    #[tokio::test]
    async fn a_hook_that_names_no_run_directory_refuses_without_a_note() {
        let scenario = Scenario::new().await;
        let outside = scenario.outside_hooks().await;
        std::fs::write(scenario.worktree.join("feature.txt"), "mine\n").unwrap();
        let staged = scenario.with_hooks(&outside, &["add", "-A"]);
        assert!(staged.status.success(), "{}", stderr(&staged));
        let made = scenario.with_hooks(&outside, &["commit", "-q", "-m", "Add my feature"]);
        assert!(made.status.success(), "{}", stderr(&made));

        let output = scenario.with_hooks(&outside, &["merge", "-q", "other"]);

        assert!(
            !output.status.success(),
            "the foreign merge must be refused: {}",
            stderr(&output)
        );
        let text = stderr(&output);
        assert!(
            text.contains("Another item's work is published in its own pull request"),
            "the refusal must tell why: {text}"
        );
        assert!(
            text.contains("The refusal could not be left in the log of this run"),
            "the agent must be told that the run's log goes without this refusal: {text}"
        );
        assert!(
            !scenario.run_dir.join("commit-refused-foreign-merge").exists(),
            "no note in the run directory named by the hooks of that run"
        );
        assert!(
            !scenario.home.join("commit-refused-foreign-merge").exists(),
            "no note beside the hooks that named this home"
        );
    }

    // A repository without a `[repos.NAME.checks]` table still has its foreign merges refused in a per-item run: the
    // table names the test files of the other checks, and the merge check needs none of them.
    #[tokio::test]
    async fn a_foreign_merge_is_refused_in_a_repository_without_a_checks_table() {
        let scenario = Scenario::new().await;
        let config = "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n\
             [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n";
        std::fs::write(scenario.home.join("agents.toml"), config).unwrap();
        std::fs::write(scenario.worktree.join("feature.txt"), "mine\n").unwrap();
        let staged = scenario.per_item(&["add", "-A"]);
        assert!(staged.status.success(), "{}", stderr(&staged));
        let made = scenario.per_item(&["commit", "-q", "-m", "Add my feature"]);
        assert!(made.status.success(), "{}", stderr(&made));

        let output = scenario.per_item(&["merge", "-q", "other"]);

        assert!(
            !output.status.success(),
            "the foreign merge must be refused: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("Another item's work is published in its own pull request"),
            "the refusal must tell why: {}",
            stderr(&output)
        );
        assert!(
            scenario.merging(),
            "the tree stays in the merge state, where the agent can abort it"
        );
    }
}
