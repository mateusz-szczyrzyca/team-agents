//! The hooks directory of an agent's runs, with real git: the guard is asked about every commit, a refusal stops it, and
//! the repository's own hooks go on running.

#[cfg(test)]
mod commit_guard_hooks {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, EnvName};
    use agent_runtime::commit_guard::COMMIT_REFUSED_STATUS;
    use agent_runtime::commit_guard::hooks::install_hooks;
    use agent_runtime::git::{CommitIdentity, Git};

    fn git_in(dir: &Path, hooks: Option<&Path>, args: &[&str]) -> Output {
        let mut command = Command::new("git");
        command.args(["-c", "commit.gpgsign=false"]);
        if let Some(hooks) = hooks {
            command.arg("-c").arg(format!("core.hooksPath={}", hooks.display()));
        }
        command
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap()
    }

    /// The status with which the stand-in for `agent` refuses a commit.
    fn refusal() -> i32 {
        i32::from(COMMIT_REFUSED_STATUS)
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    fn executable(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    struct Repository {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        repo: PathBuf,
    }

    fn repository() -> Repository {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        assert!(git_in(&repo, None, &["init", "-q", "-b", "main"]).status.success());
        Repository { _tmp: tmp, root, repo }
    }

    /// A stand-in for `agent`: it writes its arguments to `calls` and ends with `code`.
    fn stand_in(dir: &Path, calls: &Path, code: i32) -> PathBuf {
        let path = dir.join("agent");
        executable(
            &path,
            &format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit {code}\n", calls.display()),
        );
        path
    }

    fn commit(repo: &Path, hooks: &Path, message: &str) -> Output {
        std::fs::write(repo.join("file.txt"), message).unwrap();
        assert!(git_in(repo, None, &["add", "-A"]).status.success());
        git_in(repo, Some(hooks), &["commit", "-q", "-m", message])
    }

    fn commits(repo: &Path) -> usize {
        let output = git_in(repo, None, &["rev-list", "--count", "--all"]);
        String::from_utf8(output.stdout).unwrap().trim().parse().unwrap()
    }

    // Rule: the guard is asked about each commit with the file that holds its message, and a refusal stops the commit.
    #[tokio::test]
    async fn the_guard_is_asked_with_the_message_file_and_its_refusal_stops_the_commit() {
        let world = repository();
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, refusal());
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();

        let output = commit(&world.repo, &hooks, "Format the test");

        assert!(!output.status.success());
        assert_eq!(commits(&world.repo), 0);
        let asked = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(asked.starts_with("guard-commit "), "{asked}");
        assert!(asked.trim_end().ends_with("COMMIT_EDITMSG"), "{asked}");
    }

    // Rule: a commit the guard lets through is made.
    #[tokio::test]
    async fn a_commit_the_guard_allows_is_made() {
        let world = repository();
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, 0);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();

        let output = commit(&world.repo, &hooks, "Cover one more case");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(commits(&world.repo), 1);
    }

    // Rule: the repository's own hooks keep running: the other hooks are linked in, its commit-msg runs after the guard
    // allows and not when the guard refuses, and the samples are left out.
    #[tokio::test]
    async fn the_hooks_of_the_repository_keep_running() {
        let world = repository();
        let hooks_of_repo = world.repo.join(".git/hooks");
        executable(
            &hooks_of_repo.join("pre-commit"),
            &format!("#!/bin/sh\necho pre >> '{}'\n", world.root.join("seen").display()),
        );
        executable(
            &hooks_of_repo.join("commit-msg"),
            &format!(
                "#!/bin/sh\necho \"msg $1\" >> '{}'\n",
                world.root.join("seen").display()
            ),
        );
        executable(&hooks_of_repo.join("post-merge.sample"), "#!/bin/sh\n");
        let calls = world.root.join("calls");
        let allowing = stand_in(&world.root, &calls, 0);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &allowing)
            .await
            .unwrap();

        let made = commit(&world.repo, &hooks, "One");
        let seen = std::fs::read_to_string(world.root.join("seen")).unwrap_or_default();

        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        assert!(seen.starts_with("pre\nmsg "), "{seen}");
        assert!(!hooks.join("post-merge.sample").exists());

        std::fs::remove_file(world.root.join("seen")).unwrap();
        let refusing = stand_in(&world.root, &calls, refusal());
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &refusing)
            .await
            .unwrap();

        let refused = commit(&world.repo, &hooks, "Two");
        let seen = std::fs::read_to_string(world.root.join("seen")).unwrap_or_default();

        assert!(!refused.status.success());
        assert_eq!(seen, "pre\n");
    }

    // Rule: a path with a quote in it is written into the hook as it is.
    #[tokio::test]
    async fn a_path_with_a_quote_is_written_as_it_is() {
        let world = repository();
        let calls = world.root.join("calls");
        let quoted = world.root.join("it's here");
        std::fs::create_dir(&quoted).unwrap();
        let agent = stand_in(&quoted, &calls, 0);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();

        let output = commit(&world.repo, &hooks, "Quoted");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(
            std::fs::read_to_string(&calls)
                .unwrap_or_default()
                .starts_with("guard-commit ")
        );
    }

    // Rule: only the guard's refusal (exit status 1) stops a commit: where the program of the harness is missing or
    // fails in another way, the commit is made and the checks before the review look at it.
    #[tokio::test]
    async fn a_guard_that_is_missing_or_fails_otherwise_does_not_stop_the_commit() {
        let world = repository();
        let calls = world.root.join("calls");
        let missing = world.root.join("no-such-agent");
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &missing)
            .await
            .unwrap();

        let without_program = commit(&world.repo, &hooks, "One");

        assert!(
            without_program.status.success(),
            "{}",
            String::from_utf8_lossy(&without_program.stderr)
        );

        let crashing = stand_in(&world.root, &calls, 101);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &crashing)
            .await
            .unwrap();

        let after_a_crash = commit(&world.repo, &hooks, "Two");

        assert!(
            after_a_crash.status.success(),
            "{}",
            String::from_utf8_lossy(&after_a_crash.stderr)
        );
    }

    // Rule: a hook of the repository that fails still fails the commit, and its status is the commit's: the commit-msg of
    // the repository runs after the guard allows and its exit code is the hook's.
    #[tokio::test]
    async fn a_hook_of_the_repository_that_fails_still_fails_the_commit() {
        let world = repository();
        let hooks_of_repo = world.repo.join(".git/hooks");
        executable(&hooks_of_repo.join("pre-commit"), "#!/bin/sh\nexit 1\n");
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, 0);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();

        let by_pre_commit = commit(&world.repo, &hooks, "One");

        assert!(!by_pre_commit.status.success());
        assert_eq!(commits(&world.repo), 0);

        std::fs::remove_file(hooks_of_repo.join("pre-commit")).unwrap();
        executable(&hooks_of_repo.join("commit-msg"), "#!/bin/sh\nexit 7\n");
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks2"), &agent)
            .await
            .unwrap();

        let by_commit_msg = commit(&world.repo, &hooks, "Two");

        assert!(!by_commit_msg.status.success());
        assert_eq!(commits(&world.repo), 0);
    }

    // Rule: a repository that names its hooks directory itself (`core.hooksPath`) keeps them too.
    #[tokio::test]
    async fn a_repository_with_a_hooks_path_of_its_own_keeps_its_hooks() {
        let world = repository();
        let own = world.root.join("own-hooks");
        executable(
            &own.join("pre-commit"),
            &format!("#!/bin/sh\necho pre >> '{}'\n", world.root.join("seen").display()),
        );
        assert!(
            git_in(&world.repo, None, &["config", "core.hooksPath", own.to_str().unwrap()])
                .status
                .success()
        );
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, 0);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();

        let output = commit(&world.repo, &hooks, "One");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            std::fs::read_to_string(world.root.join("seen")).unwrap_or_default(),
            "pre\n"
        );
    }

    /// A handle that has, in its environment, the `core.hooksPath` of an outer run: what a `cargo test` started by an
    /// agent's run inherits.
    fn under_an_outer_run(dir: &Path, outer_hooks: &Path) -> Git {
        let name = |text: &str| EnvName::from_str(text).unwrap();
        handle(dir)
            .with_env(name("GIT_CONFIG_COUNT"), "1")
            .with_env(name("GIT_CONFIG_KEY_0"), "core.hooksPath")
            .with_env(name("GIT_CONFIG_VALUE_0"), outer_hooks.to_str().unwrap())
    }

    // Rule: the hooks of the repository are found whatever `core.hooksPath` the environment names: the one of an outer
    // run is not the repository's own.
    #[tokio::test]
    async fn the_hooks_of_the_repository_are_found_whatever_hooks_path_the_environment_names() {
        let world = repository();
        let seen = world.root.join("seen");
        executable(
            &world.repo.join(".git/hooks/pre-commit"),
            &format!("#!/bin/sh\necho own >> '{}'\n", seen.display()),
        );
        let outer = world.root.join("outer-hooks");
        executable(
            &outer.join("pre-commit"),
            &format!("#!/bin/sh\necho outer >> '{}'\n", seen.display()),
        );
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, 0);
        let hooks = install_hooks(
            &under_an_outer_run(&world.repo, &outer),
            &world.root.join("hooks"),
            &agent,
        )
        .await
        .unwrap();

        let output = commit(&world.repo, &hooks, "One");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::fs::read_to_string(&seen).unwrap_or_default(), "own\n");
    }

    // Rule: the hooks act for the repository they were made for: a commit in another repository, made while the same
    // environment names this directory, runs that repository's own hooks — also one the first has none of — and never
    // asks the guard.
    #[tokio::test]
    async fn a_commit_in_a_second_repository_runs_its_own_hooks_and_does_not_ask_the_guard() {
        let world = repository();
        let seen = world.root.join("seen");
        executable(
            &world.repo.join(".git/hooks/pre-commit"),
            &format!("#!/bin/sh\necho first >> '{}'\n", seen.display()),
        );
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, refusal());
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();
        let second = world.root.join("second");
        std::fs::create_dir(&second).unwrap();
        assert!(git_in(&second, None, &["init", "-q", "-b", "main"]).status.success());
        for (name, word) in [("pre-commit", "pre"), ("commit-msg", "msg"), ("post-commit", "post")] {
            executable(
                &second.join(".git/hooks").join(name),
                &format!("#!/bin/sh\necho {word} >> '{}'\n", seen.display()),
            );
        }

        let output = commit(&second, &hooks, "In the second repository");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::fs::read_to_string(&seen).unwrap_or_default(), "pre\nmsg\npost\n");
        assert!(!calls.exists());
    }

    // Rule: only the status of the refusal stops a commit; the general failure status of the program (1: it cannot start, it
    // cannot write) and its usage status (2) let it through, as a crash does.
    #[tokio::test]
    async fn the_general_failure_statuses_of_the_program_do_not_stop_the_commit() {
        let world = repository();
        let calls = world.root.join("calls");
        for (n, status) in [1, 2, 126, 127].into_iter().enumerate() {
            assert_ne!(status, refusal(), "the refusal has a status of its own");
            let agent = stand_in(&world.root, &calls, status);
            let hooks = install_hooks(&handle(&world.repo), &world.root.join(format!("hooks{n}")), &agent)
                .await
                .unwrap();

            let output = commit(&world.repo, &hooks, &format!("Commit {n}"));

            assert!(
                output.status.success(),
                "status {status}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert_eq!(commits(&world.repo), 4);
    }

    #[tokio::test]
    async fn initializing_and_cloning_under_a_run_are_quiet() {
        let world = repository();
        let calls = world.root.join("calls");
        let agent = stand_in(&world.root, &calls, refusal());
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();
        assert!(
            git_in(&world.repo, None, &["commit", "-q", "--allow-empty", "-m", "Seed"])
                .status
                .success()
        );

        let initialized = git_in(&world.root, Some(&hooks), &["init", "-q", "-b", "main", "initialized"]);
        assert_eq!(initialized.status.code(), Some(0));
        assert_eq!(String::from_utf8(initialized.stderr).unwrap(), "");
        let cloned = git_in(
            &world.root,
            Some(&hooks),
            &["clone", "-q", world.repo.to_str().unwrap(), "cloned"],
        );
        assert_eq!(cloned.status.code(), Some(0));
        assert_eq!(String::from_utf8(cloned.stderr).unwrap(), "");
        assert!(!calls.exists(), "neither operation asks the commit guard");
    }

    #[tokio::test]
    async fn a_hook_discovers_the_repository_with_one_git_call() {
        let world = repository();
        let agent = stand_in(&world.root, &world.root.join("guard-calls"), 0);
        let hooks = install_hooks(&handle(&world.repo), &world.root.join("hooks"), &agent)
            .await
            .unwrap();
        let bin = world.root.join("bin");
        let calls = world.root.join("git-calls");
        executable(
            &bin.join("git"),
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$HOOK_TEST_CALLS\"\nPATH=\"$HOOK_TEST_PATH\" exec git \"$@\"\n",
        );
        let path = std::env::var_os("PATH").unwrap();
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(&path));
        let wrapped_path = std::env::join_paths(paths).unwrap();
        for name in ["reference-transaction", "commit-msg"] {
            std::fs::write(&calls, "").unwrap();
            let output = Command::new(hooks.join(name))
                .arg(world.root.join("message"))
                .current_dir(&world.repo)
                .env("PATH", &wrapped_path)
                .env("HOOK_TEST_PATH", &path)
                .env("HOOK_TEST_CALLS", &calls)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{name}");
            assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1, "{name}");
        }
    }
}
