//! The prompt of a run in the per-item publication mode: the per-item role and team-items texts are chosen for a
//! `PerItem` team, and a team in the integration mode keeps the old ones. The texts are stand-ins that show their own
//! path and variables, as in `run_compose.rs`.

#[cfg(test)]
mod run_compose_per_item {
    use std::num::NonZeroU32;
    use std::path::Path;
    use std::str::FromStr;

    use agent_core::config::{Language, PublicationMode, RepoName};
    use agent_core::ids::TaskId;
    use agent_core::kinds::{Role, Tier};
    use agent_core::prompt::{HarnessPrompt, PromptId};
    use agent_core::task_list::{Item, ItemMark};
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::prompts::PromptLoader;
    use agent_runtime::run::compose::{
        PromptInput, PromptKind, PromptTexts, SandboxedRun, Serena, TeamItem, compose, compose_with_publication,
        with_coordinator_role_for_publication,
    };

    /// The stand-in for a file: its path in brackets, then each of its variables as `name={{name}}`.
    fn stand_in(path: &str, variables: &[&str]) -> String {
        let shown: Vec<String> = variables.iter().map(|name| format!("{name}={{{{{name}}}}}")).collect();
        if shown.is_empty() {
            format!("[{path}]\n")
        } else {
            format!("[{path}] {}\n", shown.join(" "))
        }
    }

    /// A prompts directory with a stand-in for every text of both catalogs.
    fn prompts_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let specs = HarnessPrompt::ALL
            .iter()
            .map(|id| id.spec())
            .chain(PromptId::ALL.iter().map(|id| id.spec()));
        for spec in specs {
            let path = dir.path().join(spec.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, stand_in(spec.path(), spec.variables())).unwrap();
        }
        dir
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        harness: HarnessPrompts,
        rules: PromptLoader,
        task: TaskId,
        repo: RepoName,
    }

    async fn fixture() -> Fixture {
        let dir = prompts_dir();
        let language = Language::default();
        Fixture {
            harness: HarnessPrompts::load(dir.path(), &language).await.unwrap(),
            rules: PromptLoader::load(dir.path(), &language).await.unwrap(),
            _dir: dir,
            task: TaskId::from_str("task-20261111-153601-k3x9").unwrap(),
            repo: RepoName::from_str("team-agents").unwrap(),
        }
    }

    impl Fixture {
        fn input(&self, role: Role, tier: Tier) -> PromptInput<'_> {
            PromptInput {
                kind: PromptKind::First,
                agent: "claude-1",
                tier,
                role,
                task: &self.task,
                repo: &self.repo,
                worktree: Path::new("/w/team-agents/task-1"),
                questions_file: Path::new("/h/tasks/task-1/questions-2.md"),
                number: NonZeroU32::new(2).unwrap(),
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

        fn compose(&self, input: &PromptInput<'_>) -> String {
            compose(
                &PromptTexts {
                    harness: &self.harness,
                    rules: &self.rules,
                },
                input,
            )
            .unwrap()
        }
    }

    fn item(expected: Option<&str>, checks: Option<&str>) -> Item {
        Item {
            id: "2.3".parse().unwrap(),
            title: "The daemon".to_owned(),
            mark: ItemMark::Open,
            description: "Build it.".to_owned(),
            expected_result: expected.map(str::to_owned),
            checks: checks.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn a_per_item_team_gets_the_per_item_role_texts_and_an_integration_team_the_old_ones() {
        let f = fixture().await;
        let texts = PromptTexts {
            harness: &f.harness,
            rules: &f.rules,
        };
        let input = f.input(Role::Member, Tier::Normal);

        let per_item = compose_with_publication(&texts, &input, PublicationMode::PerItem).unwrap();
        assert!(per_item.contains("[harness/run/role-member-per-item.md]"), "{per_item}");
        assert!(!per_item.contains("[harness/run/role-member.md]"), "{per_item}");

        let integration = compose_with_publication(&texts, &input, PublicationMode::Integration).unwrap();
        assert_eq!(integration, compose(&texts, &input).unwrap());
        assert!(integration.contains("[harness/run/role-member.md]"), "{integration}");

        let coordinator =
            with_coordinator_role_for_publication("body".to_owned(), &texts, PublicationMode::PerItem).unwrap();
        assert!(
            coordinator.contains("[harness/run/role-coordinator-per-item.md]"),
            "{coordinator}"
        );
    }

    #[tokio::test]
    async fn a_per_item_team_gets_the_per_item_team_items_text_and_an_integration_team_the_old_one() {
        let f = fixture().await;
        let texts = PromptTexts {
            harness: &f.harness,
            rules: &f.rules,
        };
        let one = item(None, None);
        let items = [TeamItem {
            item: &one,
            assignee: Some("gemini-1"),
        }];
        let mut input = f.input(Role::Coordinator, Tier::Normal);
        input.team_items = &items;

        let per_item = compose_with_publication(&texts, &input, PublicationMode::PerItem).unwrap();
        assert!(per_item.contains("[harness/run/team-items-per-item.md]"), "{per_item}");
        assert!(!per_item.contains("[harness/run/team-items.md]"), "{per_item}");

        let integration = compose_with_publication(&texts, &input, PublicationMode::Integration).unwrap();
        assert_eq!(integration, f.compose(&input));
        assert!(integration.contains("[harness/run/team-items.md]"), "{integration}");
    }
}
