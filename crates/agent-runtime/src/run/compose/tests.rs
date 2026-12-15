//! Reported resumes retain session context and repeat only changed assignments.

use super::*;
use agent_core::config::Language;
use agent_core::task_list::ItemMark;

#[tokio::test]
async fn an_ordinary_coordinators_reported_resume_does_not_repeat_the_role() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = Language::default();
    let harness = HarnessPrompts::load(&directory, &language).await.unwrap();
    let rules = PromptLoader::load(&directory, &language).await.unwrap();
    let texts = PromptTexts {
        harness: &harness,
        rules: &rules,
    };
    let task = "task-20261111-153601-k3x9".parse().unwrap();
    let repo = "team-agents".parse().unwrap();
    let input = PromptInput {
        kind: PromptKind::Resume(ResumeReason::Reported),
        agent: "claude-1",
        tier: Tier::Normal,
        role: Role::Coordinator,
        task: &task,
        repo: &repo,
        worktree: Path::new("/w/task"),
        questions_file: Path::new("/h/questions-2.md"),
        number: NonZeroU32::new(2).unwrap(),
        brief: "UNIQUE BRIEF TEXT",
        item: None,
        item_changed: false,
        session_prompt: Some(Path::new("/h/tasks/task/session-prompt.md")),
        team_items: &[],
        checkpoint: None,
        serena: Serena::Given,
        sandboxed: SandboxedRun::Unsandboxed,
    };
    let prompt = compose(&texts, &input).unwrap();
    assert!(!prompt.contains("# Your role: coordinator"), "{prompt}");
    let with_role = with_coordinator_role(prompt.clone(), &texts).unwrap();
    assert!(with_role.starts_with(&prompt), "{with_role}");
    assert!(with_role.contains("# Your role: coordinator"), "{with_role}");
}

#[tokio::test]
async fn reported_resumes_repeat_only_changed_items_and_the_coordinators_team() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = Language::default();
    let harness = HarnessPrompts::load(&directory, &language).await.unwrap();
    let rules = PromptLoader::load(&directory, &language).await.unwrap();
    let task = "task-20261111-153601-k3x9".parse().unwrap();
    let repo = "team-agents".parse().unwrap();
    let item = Item {
        id: "2.3".parse().unwrap(),
        title: "The daemon".to_owned(),
        mark: ItemMark::Open,
        description: "Build it.".to_owned(),
        expected_result: None,
        checks: None,
    };
    let team_items = [TeamItem {
        item: &item,
        assignee: Some("claude-2"),
    }];
    for (role, item_changed) in [(Role::Solo, false), (Role::Solo, true), (Role::Coordinator, false)] {
        let input = PromptInput {
            kind: PromptKind::Resume(ResumeReason::Reported),
            agent: "claude-1",
            tier: Tier::Normal,
            role,
            task: &task,
            repo: &repo,
            worktree: Path::new("/w/task"),
            questions_file: Path::new("/h/questions-2.md"),
            number: NonZeroU32::new(2).unwrap(),
            brief: "UNIQUE BRIEF TEXT",
            item: Some(&item),
            item_changed,
            session_prompt: Some(Path::new("/h/tasks/task/session-prompt.md")),
            team_items: if role == Role::Coordinator { &team_items } else { &[] },
            checkpoint: None,
            serena: Serena::Given,
            sandboxed: SandboxedRun::Unsandboxed,
        };
        let prompt = compose(
            &PromptTexts {
                harness: &harness,
                rules: &rules,
            },
            &input,
        )
        .unwrap();
        assert!(prompt.starts_with("# YOUR SESSION GOES ON\n"), "{prompt}");
        assert!(prompt.contains("`/h/tasks/task/session-prompt.md`"), "{prompt}");
        assert_eq!(prompt.contains("## Your item: 2.3"), item_changed, "{prompt}");
        assert_eq!(
            prompt.contains("## The items of your team"),
            role == Role::Coordinator,
            "{prompt}"
        );
        for omitted in [
            "UNIQUE BRIEF TEXT",
            "# Rust developer rules",
            "# Working context",
            "# Finding code",
        ] {
            assert!(!prompt.contains(omitted), "{omitted}: {prompt}");
        }
    }
}

/// The prompt of a solo run of `kind` for item 2.3, composed as a run whose plan is `plan`.
async fn solo_prompt_of_item(kind: PromptKind, plan: PlanStart) -> String {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = Language::default();
    let harness = HarnessPrompts::load(&directory, &language).await.unwrap();
    let rules = PromptLoader::load(&directory, &language).await.unwrap();
    let task = "task-20261111-153601-k3x9".parse().unwrap();
    let repo = "team-agents".parse().unwrap();
    let item = Item {
        id: "2.3".parse().unwrap(),
        title: "The daemon".to_owned(),
        mark: ItemMark::Open,
        description: "Build it.".to_owned(),
        expected_result: None,
        checks: None,
    };
    let input = PromptInput {
        kind,
        agent: "claude-1",
        tier: Tier::Normal,
        role: Role::Solo,
        task: &task,
        repo: &repo,
        worktree: Path::new("/w/task"),
        questions_file: Path::new("/h/questions-2.md"),
        number: NonZeroU32::new(2).unwrap(),
        brief: "UNIQUE BRIEF TEXT",
        item: Some(&item),
        item_changed: true,
        session_prompt: Some(Path::new("/h/tasks/task/session-prompt.md")),
        team_items: &[],
        checkpoint: None,
        serena: Serena::Given,
        sandboxed: SandboxedRun::Unsandboxed,
    };
    compose_with_plan(
        &PromptTexts {
            harness: &harness,
            rules: &rules,
        },
        &input,
        plan,
    )
    .unwrap()
}

/// The sentence a run of another item is told.
const NEW_PLAN: &str = "The plan of your previous item is closed; the harness keeps it. Write `.agent/plan.md` anew for item 2.3: your step IDs start where you start them.";

#[tokio::test]
async fn the_first_run_of_another_item_is_told_to_write_a_new_plan() {
    let prompt = solo_prompt_of_item(PromptKind::First, PlanStart::Closed).await;

    let item = prompt.find("## Your item: 2.3").expect("the item section");
    let told = prompt.find(NEW_PLAN).expect("the new plan section");
    assert!(item < told, "{prompt}");
}

#[tokio::test]
async fn a_fix_pass_is_not_told_to_write_a_new_plan() {
    for kind in [PromptKind::First, PromptKind::Resume(ResumeReason::Reported)] {
        let prompt = solo_prompt_of_item(kind, PlanStart::Continued).await;

        assert!(!prompt.contains("The plan of your previous item"), "{prompt}");
    }
}

#[tokio::test]
async fn a_resumed_run_of_another_item_is_told_to_write_a_new_plan_after_its_item() {
    let prompt = solo_prompt_of_item(PromptKind::Resume(ResumeReason::Reported), PlanStart::Closed).await;

    let item = prompt.find("## Your item: 2.3").expect("the item section");
    let told = prompt.find(NEW_PLAN).expect("the new plan section");
    assert!(item < told, "{prompt}");
}

/// As [`solo_prompt_of_item`], whose item is the one of the run before when `item_changed` is false.
async fn solo_prompt_of_item_with(kind: PromptKind, plan: PlanStart, item_changed: bool) -> String {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = Language::default();
    let harness = HarnessPrompts::load(&directory, &language).await.unwrap();
    let rules = PromptLoader::load(&directory, &language).await.unwrap();
    let task = "task-20261111-153601-k3x9".parse().unwrap();
    let repo = "team-agents".parse().unwrap();
    let item = Item {
        id: "2.3".parse().unwrap(),
        title: "The daemon".to_owned(),
        mark: ItemMark::Open,
        description: "Build it.".to_owned(),
        expected_result: None,
        checks: None,
    };
    let input = PromptInput {
        kind,
        agent: "claude-1",
        tier: Tier::Normal,
        role: Role::Solo,
        task: &task,
        repo: &repo,
        worktree: Path::new("/w/task"),
        questions_file: Path::new("/h/questions-2.md"),
        number: NonZeroU32::new(2).unwrap(),
        brief: "UNIQUE BRIEF TEXT",
        item: Some(&item),
        item_changed,
        session_prompt: Some(Path::new("/h/tasks/task/session-prompt.md")),
        team_items: &[],
        checkpoint: None,
        serena: Serena::Given,
        sandboxed: SandboxedRun::Unsandboxed,
    };
    compose_with_plan(
        &PromptTexts {
            harness: &harness,
            rules: &rules,
        },
        &input,
        plan,
    )
    .unwrap()
}

#[tokio::test]
async fn a_resumed_run_of_the_next_part_of_the_same_item_is_told_to_write_a_new_plan() {
    let prompt = solo_prompt_of_item_with(PromptKind::Resume(ResumeReason::Reported), PlanStart::Closed, false).await;

    assert!(prompt.contains(NEW_PLAN), "{prompt}");
    assert!(!prompt.contains("## Your item: 2.3"), "{prompt}");
}

#[tokio::test]
async fn a_sandboxed_first_prompt_tells_the_run_that_git_fetch_fails_in_the_sandbox() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = Language::default();
    let harness = HarnessPrompts::load(&directory, &language).await.unwrap();
    let rules = PromptLoader::load(&directory, &language).await.unwrap();
    let texts = PromptTexts {
        harness: &harness,
        rules: &rules,
    };
    let task = "task-20261111-153601-k3x9".parse().unwrap();
    let repo = "team-agents".parse().unwrap();
    let input = |sandboxed: SandboxedRun| PromptInput {
        kind: PromptKind::First,
        agent: "claude-1",
        tier: Tier::Normal,
        role: Role::Solo,
        task: &task,
        repo: &repo,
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
        sandboxed,
    };
    let sandboxed = compose(&texts, &input(SandboxedRun::Sandboxed)).unwrap();
    assert!(sandboxed.contains("it fails in the sandbox"), "{sandboxed}");
    let not_sandboxed = compose(&texts, &input(SandboxedRun::Unsandboxed)).unwrap();
    assert!(!not_sandboxed.contains("it fails in the sandbox"), "{not_sandboxed}");
}
