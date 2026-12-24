//! The role rules a repository names in `[repo.prompts]`: the named files under `rules/<repo>/` are read, passed
//! through verbatim, routed to the developer roles (including the security checker) and to reviewers for that
//! repository only, and failures of missing or non-UTF-8 files are reported.

#[cfg(test)]
mod project_rules_prompts {
    use std::num::NonZeroU32;
    use std::path::Path;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, Language, RepoName};
    use agent_core::ids::TaskId;
    use agent_core::kinds::{Role, Tier};
    use agent_core::prompt::{HarnessPrompt, PromptId};
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::prompts::{PromptLoader, read_project_rule_files};
    use agent_runtime::run::compose::{PromptInput, PromptKind, PromptTexts, SandboxedRun, Serena, compose};
    use agent_runtime::settings::Settings;
    use agent_runtime::store::Home;

    const CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["claude-1"]

[repos.a]
base_branch = "main"
gate = ["true"]

[repos.b]
base_branch = "main"
gate = ["true"]
"#;

    fn home_in(dir: &tempfile::TempDir) -> Home {
        Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap())
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn stand_in(path: &str, variables: &[&str]) -> String {
        let shown: Vec<String> = variables.iter().map(|name| format!("{name}={{{{{name}}}}}")).collect();
        if shown.is_empty() {
            format!("[{path}]\n")
        } else {
            format!("[{path}] {}\n", shown.join(" "))
        }
    }

    fn prompts_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let specs = HarnessPrompt::ALL
            .iter()
            .map(|id| id.spec())
            .chain(PromptId::ALL.iter().map(|id| id.spec()));
        for spec in specs {
            write(&dir.path().join(spec.path()), &stand_in(spec.path(), spec.variables()));
        }
        dir
    }

    fn repo_name(name: &str) -> RepoName {
        name.parse().unwrap()
    }

    fn input<'a>(repo: &'a RepoName, task: &'a TaskId, role: Role, tier: Tier) -> PromptInput<'a> {
        PromptInput {
            kind: PromptKind::First,
            agent: "claude-1",
            tier,
            role,
            task,
            repo,
            worktree: Path::new("/w/task"),
            questions_file: Path::new("/h/questions-1.md"),
            number: NonZeroU32::new(1).unwrap(),
            brief: "",
            item: None,
            item_changed: false,
            session_prompt: None,
            team_items: &[],
            checkpoint: None,
            serena: Serena::Without,
            sandboxed: SandboxedRun::Unsandboxed,
        }
    }

    async fn texts_for(home: &Home) -> (HarnessPrompts, PromptLoader) {
        let dir = prompts_dir();
        let language = Language::default();
        let harness = HarnessPrompts::load(dir.path(), &language).await.unwrap();
        let settings = Settings::load(home).await.unwrap();
        let files = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .unwrap();
        let rules = PromptLoader::load(dir.path(), &language)
            .await
            .unwrap()
            .with_project_rules(&files);
        (harness, rules)
    }

    fn compose_for(harness: &HarnessPrompts, rules: &PromptLoader, input: &PromptInput<'_>) -> String {
        compose(&PromptTexts { harness, rules }, input).unwrap()
    }

    const DEVELOPER: &str = "CUSTOM DEVELOPER {{not_a_variable}}\n";
    const REVIEWER: &str = "CUSTOM REVIEWER {{also_not_a_variable}}\n";

    #[tokio::test]
    async fn custom_rule_texts_reach_their_roles_verbatim_and_only_for_their_repository() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(
            &home.rules_dir().join("a.toml"),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\nreviewer_rules = \"review.md\"\n",
        );
        write(&home.rules_dir().join("a/dev.md"), DEVELOPER);
        write(&home.rules_dir().join("a/review.md"), REVIEWER);
        let (harness, rules) = texts_for(&home).await;
        let a = repo_name("a");
        let b = repo_name("b");
        let task = TaskId::from_str("task-20261111-153601-k3x9").unwrap();

        for (role, tier) in [
            (Role::Solo, Tier::Normal),
            (Role::Coordinator, Tier::Normal),
            (Role::Member, Tier::Normal),
            (Role::Worker, Tier::Worker),
            (Role::Member, Tier::Investigator),
            (Role::Investigator, Tier::Investigator),
            (Role::Security, Tier::Investigator),
        ] {
            let prompt = compose_for(&harness, &rules, &input(&a, &task, role, tier));
            assert!(prompt.contains(DEVELOPER), "{role:?} {tier:?}: {prompt}");
            assert!(!prompt.contains("[agent/rust-developer.md]"), "{role:?} {tier:?}");
            assert!(
                !prompt.contains("[worker-agent/rust-developer.md]"),
                "{role:?} {tier:?}"
            );
            assert!(
                !prompt.contains("[investigator/rust-developer.md]"),
                "{role:?} {tier:?}"
            );
        }

        let reviewer = compose_for(&harness, &rules, &input(&a, &task, Role::Reviewer, Tier::Investigator));
        assert!(reviewer.contains(REVIEWER), "{reviewer}");
        assert!(!reviewer.contains("[investigator/code-review.md]"), "{reviewer}");

        let solo_b = compose_for(&harness, &rules, &input(&b, &task, Role::Solo, Tier::Normal));
        assert!(solo_b.contains("[agent/rust-developer.md]"), "{solo_b}");
        assert!(!solo_b.contains(DEVELOPER), "{solo_b}");
        let reviewer_b = compose_for(&harness, &rules, &input(&b, &task, Role::Reviewer, Tier::Investigator));
        assert!(reviewer_b.contains("[investigator/code-review.md]"), "{reviewer_b}");
        assert!(!reviewer_b.contains(REVIEWER), "{reviewer_b}");
    }

    #[tokio::test]
    async fn a_named_rule_file_that_is_missing_or_not_utf8_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(
            &home.rules_dir().join("a.toml"),
            "[repo.prompts]\ndeveloper_rules = \"missing.md\"\n",
        );
        let settings = Settings::load(&home).await.unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("a missing named rules file must be refused");
        let message = error.to_string();
        assert!(message.contains("missing.md"), "{message}");
        assert!(message.contains("developer_rules"), "{message}");
        assert!(message.contains('a'), "{message}");

        write(&home.rules_dir().join("a/missing.md"), "ok");
        let bad = home.rules_dir().join("a/dev.md");
        write(
            &home.rules_dir().join("a.toml"),
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\n",
        );
        std::fs::write(&bad, [0xff, 0xfe]).unwrap();
        let settings = Settings::load(&home).await.unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("a non-UTF-8 named rules file must be refused");
        assert!(error.to_string().contains("dev.md"), "{error}");
    }

    #[tokio::test]
    async fn a_follow_up_file_is_read_and_yielded_by_named_files() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(
            &home.rules_dir().join("a.toml"),
            "[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n",
        );
        let content = "Fix the site {{not_a_variable}}\n";
        write(&home.rules_dir().join("a/fix-site.md"), content);
        let settings = Settings::load(&home).await.unwrap();
        let files = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .unwrap();

        let named = files.named_files();
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].0, &repo_name("a"));
        assert_eq!(named[0].1.as_str(), "fix-site.md");
        assert_eq!(named[0].2, content);
    }

    #[tokio::test]
    async fn a_broken_follow_up_file_reports_its_cause() {
        use agent_runtime::prompts::ProjectRuleFilesError;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(
            &home.rules_dir().join("a.toml"),
            "[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }]\n",
        );
        let settings = Settings::load(&home).await.unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("a missing follow_up file must be refused");
        assert!(
            matches!(&error, ProjectRuleFilesError::Missing { key, .. } if *key == "follow_up"),
            "{error:?}"
        );
        let missing = error.to_string();
        assert!(missing.contains("does not exist"), "{missing}");

        let path = home.rules_dir().join("a/fix-site.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("a non-UTF-8 follow_up file must be refused");
        assert!(
            matches!(&error, ProjectRuleFilesError::NotUtf8 { key, .. } if *key == "follow_up"),
            "{error:?}"
        );
        let not_utf8 = error.to_string();
        assert!(not_utf8.contains("not UTF-8"), "{not_utf8}");
        assert_ne!(missing, not_utf8);
    }

    const AGENT_CHECK: &str =
        "[repo.stages]\nafter_pr_merged = [{ name = \"changelog-reads\", kind = \"agent\", checklist = \"changelog-checklist.md\" }]\n";

    #[tokio::test]
    async fn an_agent_checklist_is_read_and_yielded_by_named_files() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(&home.rules_dir().join("a.toml"), AGENT_CHECK);
        let content = "Is the changelog written for a reader?\n";
        write(&home.rules_dir().join("a/changelog-checklist.md"), content);
        let settings = Settings::load(&home).await.unwrap();
        let files = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .unwrap();

        let named = files.named_files();
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].0, &repo_name("a"));
        assert_eq!(named[0].1.as_str(), "changelog-checklist.md");
        assert_eq!(named[0].2, content);
    }

    #[tokio::test]
    async fn a_missing_checklist_file_stops_the_start() {
        use agent_runtime::prompts::ProjectRuleFilesError;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(&home.rules_dir().join("a.toml"), AGENT_CHECK);
        let settings = Settings::load(&home).await.unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("a missing checklist file must be refused");

        assert!(
            matches!(&error, ProjectRuleFilesError::Missing { key, .. } if *key == "checklist"),
            "{error:?}"
        );
        assert!(error.to_string().contains("changelog-checklist.md"), "{error}");
    }

    #[tokio::test]
    async fn a_broken_checklist_file_reports_its_cause() {
        use agent_runtime::prompts::ProjectRuleFilesError;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), CONFIG);
        write(&home.rules_dir().join("a.toml"), AGENT_CHECK);
        let path = home.rules_dir().join("a/changelog-checklist.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        let settings = Settings::load(&home).await.unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("a non-UTF-8 checklist file must be refused");
        assert!(
            matches!(&error, ProjectRuleFilesError::NotUtf8 { key, .. } if *key == "checklist"),
            "{error:?}"
        );

        let big = "x".repeat((1 << 20) + 1);
        write(&path, &big);
        let settings = Settings::load(&home).await.unwrap();
        let error = read_project_rule_files(&home.rules_dir(), &settings.config)
            .await
            .expect_err("an over-long checklist file must be refused");
        assert!(
            matches!(&error, ProjectRuleFilesError::TooLarge { key, .. } if *key == "checklist"),
            "{error:?}"
        );
    }
}
