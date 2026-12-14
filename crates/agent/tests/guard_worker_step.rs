//! A holder's hook protects worker files; daemon bring-over uses object plumbing.

#[cfg(test)]
mod guard_worker_step {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use agent_core::config::RepoName;
    use agent_core::ids::{RunId, TaskId};
    use agent_runtime::git::{BringOver, CommitIdentity, Git};
    use agent_runtime::store::Home;

    /// A task with its own temporary home, holder branch and installed commit hook.
    struct Trial {
        /// Owns every fixture file.
        _temp: tempfile::TempDir,
        /// The isolated installation.
        home: Home,
        /// The holder's worktree.
        holder: PathBuf,
        /// Repository in which worker branches are created.
        repo: PathBuf,
        /// Run whose hook leaves refusal notes.
        run: PathBuf,
        /// Task to which the worker-step record belongs.
        task: TaskId,
    }

    /// Runs git without configuration or identity inherited from the live installation.
    fn git_output(dir: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .env_remove("AGENT_PUBLICATION")
            .output()
            .unwrap()
    }

    /// Runs a successful fixture operation and returns its UTF-8 output.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = git_output(dir, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    impl Trial {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let home_path = root.join("home");
            std::fs::create_dir_all(&home_path).unwrap();
            let home = Home::new(&home_path.to_str().unwrap().parse().unwrap());
            let bus = home.root().join("guard-agentbus");
            let requests = home.root().join("guard-requests.json");
            std::fs::write(&requests, r#"[{"id":42,"step":"1.1","status":"running"}]"#).unwrap();
            std::fs::write(
                &bus,
                format!(
                    r#"#!/bin/sh
set -eu
[ "$1" = helper-dump ] || exit 23
printf '%s\n' "$5" >> '{}/guard-bus-calls'
cat '{}'
"#,
                    home.root().display(),
                    requests.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(home.config_file(), format!("[binaries]\nagentbus = \"{}\"\n[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n", bus.display())).unwrap();
            std::os::unix::fs::symlink(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
                home.prompts_dir(),
            )
            .unwrap();
            let repo = root.join("repo");
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("first.txt"), "base\n").unwrap();
            git(&repo, &["add", "first.txt"]);
            git(&repo, &["commit", "-q", "-m", "Start"]);
            git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
            let task: TaskId = "task-20261207-060001-a1b2".parse().unwrap();
            let run_id: RunId = "run-20261207-060001-c3d4".parse().unwrap();
            let run = home.run_dir(&task, &run_id);
            std::fs::create_dir_all(&run).unwrap();
            let holder = home.worktree_dir(&"example".parse::<RepoName>().unwrap(), &task);
            std::fs::create_dir_all(holder.parent().unwrap()).unwrap();
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "holder",
                    holder.to_str().unwrap(),
                    "main",
                ],
            );
            std::fs::create_dir(holder.join(".agent")).unwrap();
            std::fs::write(
                holder.join(".agent/plan.md"),
                "Protect worker files.\n\n1. Work\n[ ] 1.1 Change file\n    For: R1\n    Files: first.txt\n",
            )
            .unwrap();
            let hooks = root.join("hooks");
            std::fs::create_dir(&hooks).unwrap();
            let hook = hooks.join("commit-msg");
            std::fs::write(
                &hook,
                format!(
                    "#!/bin/sh\nAGENTS_HOME='{}' exec '{}' guard-commit --run-dir '{}' \"$1\"\n",
                    home_path.display(),
                    env!("CARGO_BIN_EXE_agent"),
                    run.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            git(&repo, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
            Self {
                _temp: temp,
                home,
                holder,
                repo,
                run,
                task,
            }
        }

        fn record(&self, state: &str) {
            std::fs::create_dir_all(self.home.records_dir(&self.task)).unwrap();
            std::fs::write(
                self.home.records_dir(&self.task).join("worker-steps.json"),
                format!("{{\"steps\":{{\"1.1\":{state}}}}}"),
            )
            .unwrap();
        }

        fn stage(&self) {
            std::fs::write(self.holder.join("first.txt"), "holder\n").unwrap();
            git(&self.holder, &["add", "first.txt"]);
        }
    }

    /// Persisted automatic assignment still outstanding for the holder.
    const OUT: &str = r#"{"state":"out","request":42,"given":"2026-12-07T06:00:00Z"}"#;

    #[test]
    fn worker_step_amend_is_judged_against_the_replaced_commits_parent() {
        let trial = Trial::new();
        trial.stage();
        git(&trial.holder, &["commit", "-m", "Change file\n\nStep: 1.1"]);
        let before = git(&trial.holder, &["rev-parse", "HEAD"]);
        trial.record(OUT);

        let result = git_output(&trial.holder, &["commit", "--amend", "-m", "Amend file\n\nStep: 1.1"]);

        assert_eq!(result.status.code(), Some(1));
        assert_eq!(git(&trial.holder, &["rev-parse", "HEAD"]), before);
    }

    #[tokio::test]
    async fn worker_step_holder_commit_is_refused_but_daemon_bring_over_is_allowed() {
        let trial = Trial::new();
        trial.record(OUT);
        trial.stage();
        let before = git(&trial.holder, &["rev-parse", "HEAD"]);
        let result = git_output(&trial.holder, &["commit", "-m", "Change file\n\nStep: 1.1"]);
        assert_eq!(result.status.code(), Some(1));
        let told = format!(
            "{}{}",
            String::from_utf8(result.stdout).unwrap(),
            String::from_utf8(result.stderr).unwrap()
        );
        assert!(
            told.contains("Step 1.1 is with a worker (request H42): first.txt is its file."),
            "{told}"
        );
        assert_eq!(git(&trial.holder, &["rev-parse", "HEAD"]), before);
        let note = std::fs::read_to_string(trial.run.join("commit-refused-worker-step.jsonl")).unwrap();
        let note: serde_json::Value = serde_json::from_str(note.trim()).unwrap();
        assert_eq!(
            note,
            serde_json::json!({"step":"1.1", "request":42, "path":"first.txt"})
        );
        git(&trial.holder, &["restore", "--staged", "--worktree", "first.txt"]);
        let worker = trial.repo.parent().unwrap().join("worker");
        git(
            &trial.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worker",
                worker.to_str().unwrap(),
                "main",
            ],
        );
        std::fs::write(worker.join("first.txt"), "worker result\n").unwrap();
        git(&worker, &["add", "first.txt"]);
        // The worker has no holder plan or task record, so the shared hook permits its commit.
        git(&worker, &["commit", "-q", "-m", "Worker result"]);
        let commit = git(&worker, &["rev-parse", "HEAD"]).parse().unwrap();
        let handle = Git::new(
            trial.holder.to_str().unwrap().parse().unwrap(),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        );
        let result = handle
            .bring_over(&commit, &"round-20261207-060001-e5f6".parse().unwrap(), &trial.task)
            .await
            .unwrap();
        assert!(matches!(result, BringOver::Applied { .. }), "{result:?}");
        assert_eq!(git(&trial.holder, &["branch", "--show-current"]), "holder");
        assert_eq!(
            std::fs::read_to_string(trial.holder.join("first.txt")).unwrap(),
            "worker result\n"
        );
        let record: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(trial.home.records_dir(&trial.task).join("worker-steps.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["steps"]["1.1"]["state"], "out");
    }

    #[test]
    fn worker_step_missing_unreadable_or_finished_record_allows_commit() {
        for state in [
            None,
            Some(r#"{"state":"waiting","since":"2026-12-07T06:00:00Z","last_refusal":"no worker"}"#),
            Some(r#"{"state":"handed_back","at":"2026-12-07T06:00:00Z","why":"no_worker"}"#),
            Some("broken"),
        ] {
            let trial = Trial::new();
            if let Some(state) = state {
                trial.record(state);
            }
            trial.stage();
            git(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);
        }
        let trial = Trial::new();
        std::fs::create_dir_all(trial.home.records_dir(&trial.task).join("worker-steps.json")).unwrap();
        trial.stage();
        git(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);
    }
    #[tokio::test]
    async fn worker_step_finished_result_allows_holder_correction_after_bring_over() {
        let trial = Trial::new();
        trial.record(OUT);
        let worker = trial.repo.parent().unwrap().join("finished-worker");
        git(
            &trial.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "finished-worker",
                worker.to_str().unwrap(),
                "main",
            ],
        );
        std::fs::write(worker.join("first.txt"), "worker result\n").unwrap();
        git(&worker, &["add", "first.txt"]);
        git(&worker, &["commit", "-q", "-m", "Worker result"]);
        let commit = git(&worker, &["rev-parse", "HEAD"]).parse().unwrap();
        let handle = Git::new(
            trial.holder.to_str().unwrap().parse().unwrap(),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        );
        let result = handle
            .bring_over(&commit, &"round-20261207-060001-e5f6".parse().unwrap(), &trial.task)
            .await
            .unwrap();
        assert!(matches!(result, BringOver::Applied { .. }), "{result:?}");
        std::fs::write(
            trial.home.root().join("guard-requests.json"),
            r#"[{"id":42,"step":"1.1","status":"done"}]"#,
        )
        .unwrap();

        trial.stage();
        git(&trial.holder, &["commit", "-q", "-m", "Correct result\n\nStep: 1.1"]);

        assert_eq!(
            std::fs::read_to_string(trial.holder.join("first.txt")).unwrap(),
            "holder\n"
        );
        let record: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(trial.home.records_dir(&trial.task).join("worker-steps.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["steps"]["1.1"]["state"], "out");
        assert_eq!(
            std::fs::read_to_string(trial.home.root().join("guard-bus-calls")).unwrap(),
            format!("{}\n", trial.task)
        );
    }

    #[test]
    fn worker_step_finished_missing_or_unreadable_bus_request_allows_commit() {
        for facts in [
            "[]",
            r#"[{"id":42,"step":"1.1","status":"done"}]"#,
            r#"[{"id":42,"step":"1.1","status":"unclear"}]"#,
            r#"[{"id":42,"step":"1.1","status":"failed"}]"#,
            r#"[{"id":42,"step":"1.2","status":"running"}]"#,
            "broken",
        ] {
            let trial = Trial::new();
            trial.record(OUT);
            std::fs::write(trial.home.root().join("guard-requests.json"), facts).unwrap();
            trial.stage();
            git(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);
        }
        let trial = Trial::new();
        trial.record(OUT);
        std::fs::remove_file(trial.home.root().join("guard-requests.json")).unwrap();
        trial.stage();
        git(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);
    }

    #[test]
    fn worker_step_active_retry_is_protected_by_step_and_names_current_request() {
        for status in ["queued", "starting", "running"] {
            let trial = Trial::new();
            trial.record(OUT);
            std::fs::write(
                trial.home.root().join("guard-requests.json"),
                format!(r#"[{{"id":43,"step":"1.1","status":"{status}"}}]"#),
            )
            .unwrap();
            trial.stage();
            let result = git_output(&trial.holder, &["commit", "-m", "Change file\n\nStep: 1.1"]);
            assert_eq!(result.status.code(), Some(1));
            assert!(
                String::from_utf8(result.stderr)
                    .unwrap()
                    .contains("Step 1.1 is with a worker (request H43): first.txt is its file.")
            );
        }
    }

    #[test]
    fn worker_step_bus_is_not_read_without_a_staged_out_file() {
        for has_record in [false, true] {
            let trial = Trial::new();
            if has_record {
                trial.record(OUT);
            }
            std::fs::write(trial.holder.join("other.txt"), "other\n").unwrap();
            git(&trial.holder, &["add", "other.txt"]);
            git(&trial.holder, &["commit", "-q", "-m", "Change other file\n\nStep: 1.1"]);
            assert!(!trial.home.root().join("guard-bus-calls").exists());
        }
    }
    #[test]
    fn worker_step_unreadable_bus_warns_before_allowing_commit() {
        let trial = Trial::new();
        trial.record(OUT);
        std::fs::write(trial.home.root().join("guard-requests.json"), "broken").unwrap();
        trial.stage();

        let result = git_output(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);

        assert_eq!(result.status.code(), Some(0));
        let warning = String::from_utf8(result.stderr).unwrap();
        assert!(
            warning.contains("cannot read worker requests for the commit guard"),
            "{warning}"
        );
    }
    #[test]
    fn worker_step_prompt_errors_name_the_path() {
        for missing in [true, false] {
            let trial = Trial::new();
            trial.record(OUT);
            let prompts = trial.home.prompts_dir();
            std::fs::remove_file(&prompts).unwrap();
            let copied = Command::new("cp")
                .arg("-R")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"))
                .arg(&prompts)
                .status()
                .unwrap();
            assert!(copied.success());
            let path = prompts.join("harness/guard/worker-step-out.md");
            if missing {
                std::fs::remove_file(&path).unwrap();
            } else {
                std::fs::write(&path, [0xff]).unwrap();
            }
            trial.stage();

            let result = git_output(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);

            assert_eq!(result.status.code(), Some(0));
            let warning = String::from_utf8(result.stderr).unwrap();
            assert!(warning.contains(path.to_str().unwrap()), "{warning}");
        }
    }
    #[test]
    fn worker_step_plan_read_error_names_the_plan() {
        let trial = Trial::new();
        trial.record(OUT);
        let path = trial.holder.join(".agent/plan.md");
        let mut plan = std::fs::read_to_string(&path).unwrap();
        plan.push_str("    ");
        plan.push_str(&"x".repeat(1_048_576));
        plan.push('\n');
        std::fs::write(&path, plan).unwrap();
        trial.stage();

        let result = git_output(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);

        assert_eq!(result.status.code(), Some(0));
        let warning = String::from_utf8(result.stderr).unwrap();
        assert!(warning.contains("cannot parse plan"), "{warning}");
        assert!(warning.contains(path.to_str().unwrap()), "{warning}");
    }
    #[test]
    fn worker_step_closed_allows_holder_commit_without_querying_bus() {
        for mark in ["x", "-"] {
            let trial = Trial::new();
            trial.record(OUT);
            let path = trial.holder.join(".agent/plan.md");
            let plan = std::fs::read_to_string(&path)
                .unwrap()
                .replace("[ ]", &format!("[{mark}]"));
            std::fs::write(&path, plan).unwrap();
            trial.stage();
            git(&trial.holder, &["commit", "-q", "-m", "Change file\n\nStep: 1.1"]);
            assert!(!trial.home.root().join("guard-bus-calls").exists());
        }
    }
    #[test]
    fn worker_step_bus_failure_preserves_a_missing_step_refusal() {
        let trial = Trial::new();
        trial.record(OUT);
        std::fs::write(trial.home.root().join("guard-requests.json"), "broken").unwrap();
        trial.stage();

        let result = git_output(&trial.holder, &["commit", "-q", "-m", "Change file"]);

        assert_eq!(result.status.code(), Some(1));
        let warning = String::from_utf8(result.stderr).unwrap();
        assert!(warning.contains("worker files"), "{warning}");
        assert!(warning.contains("cannot read worker requests"), "{warning}");
        assert!(warning.contains("Step:"), "{warning}");
    }
}
