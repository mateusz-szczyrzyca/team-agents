use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use agent_core::config::Language;
use agent_core::ids::BranchName;
use agent_core::state::Team;
use agent_runtime::agentbus::{DelegationRequest, DelegationStatus, RequestId};
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::prompts::PromptLoader;

use super::*;
use crate::daemon::team::support::{CHAIN, crew_of, solo, task_id};

/// The three loaded catalogs of this repository.
struct Texts {
    team: TeamPrompts,
    harness: HarnessPrompts,
    rules: PromptLoader,
}

async fn texts() -> Texts {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = Language::default();
    Texts {
        team: TeamPrompts::load(&dir, &language).await.unwrap(),
        harness: HarnessPrompts::load(&dir, &language).await.unwrap(),
        rules: PromptLoader::load(&dir, &language).await.unwrap(),
    }
}

fn branch(text: &str) -> BranchName {
    text.parse().unwrap()
}

fn request() -> DelegationRequest {
    DelegationRequest {
        id: RequestId::new(NonZeroU64::new(7).unwrap()),
        from: "claude-1".parse().unwrap(),
        from_task: task_id(2),
        repo: "example".parse().unwrap(),
        branch: branch("agents/claude-1/task-20261111-153002-k3x9-1.1"),
        worktree: PathBuf::from("/srv/agents/worktrees/example/task-2"),
        request: "List the files under src/.".to_owned(),
        context: "The module is small.".to_owned(),
        status: DelegationStatus::Starting,
        worker: None,
        helper_task: None,
        summary: String::new(),
    }
}

/// Shapes the prompt of the task `n` of `team`.
fn shaped(texts: &Texts, team: &Team, n: u32, why: Option<&Why>, new_session: bool) -> String {
    let (role, _) = team.find(&task_id(n)).unwrap();
    let work = branch("agents/claude-1/task-20261111-153002-k3x9-1.1");
    let base = branch("main");
    shape(
        &texts.team,
        &PromptTexts {
            harness: &texts.harness,
            rules: &texts.rules,
        },
        &TeamRun {
            team,
            role,
            branch: &work,
            base: &base,
            why,
            new_session,
        },
        "THE COMPOSED PROMPT\n".to_owned(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_task_without_a_team_keeps_its_prompt() {
    let texts = texts().await;
    let team = solo(CHAIN);

    let prompt = shaped(&texts, &team, 1, Some(&Why::Woken), true);

    assert_eq!(prompt, "THE COMPOSED PROMPT\n");
}

#[tokio::test]
async fn the_first_run_of_a_member_gets_the_team_after_its_prompt() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 1);

    let prompt = shaped(&texts, &team, 2, None, true);

    assert!(prompt.starts_with("THE COMPOSED PROMPT\n"), "{prompt}");
    assert!(prompt.contains("## Your team"), "{prompt}");
    assert!(prompt.contains(team.id().as_str()), "the team: {prompt}");
    assert!(prompt.contains("inv-opus"), "the coordinator: {prompt}");
    assert!(prompt.contains("claude-1"), "the members: {prompt}");
    assert!(prompt.contains("glm-1"), "the workers: {prompt}");
    assert!(
        prompt.contains("`agents/claude-1/task-20261111-153002-k3x9-1.1`"),
        "the branch: {prompt}"
    );
    assert!(prompt.contains("`main`"), "the base: {prompt}");
}

#[tokio::test]
async fn the_first_run_of_a_member_is_told_to_start_by_reading_its_messages() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 1);

    let prompt = shaped(&texts, &team, 2, None, true);

    // A member that has not read the team's creation on the bus is woken again for it.
    assert!(
        prompt.contains("Start by reading your messages (`read_messages`)"),
        "{prompt}"
    );
}

#[tokio::test]
async fn a_team_without_workers_says_so() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, None, true);

    assert!(
        prompt.contains("Workers, cheap models for small jobs: none."),
        "{prompt}"
    );
}

#[tokio::test]
async fn a_resumed_session_is_not_told_the_team_again() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, None, false);

    assert_eq!(prompt, "THE COMPOSED PROMPT\n");
}

#[tokio::test]
async fn a_member_that_is_woken_for_the_first_time_gets_its_prompt_the_team_and_the_wake() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, Some(&Why::Woken), true);

    assert!(prompt.starts_with("THE COMPOSED PROMPT\n"), "{prompt}");
    let team_at = prompt.find("## Your team").expect("the team");
    let wake_at = prompt.find("YOU HAVE BEEN WOKEN UP").expect("the wake");
    assert!(team_at < wake_at, "{prompt}");
}

#[tokio::test]
async fn a_resumed_member_that_is_woken_gets_only_the_wake() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, Some(&Why::Woken), false);

    assert!(prompt.starts_with("# YOU HAVE BEEN WOKEN UP (team "), "{prompt}");
    assert!(prompt.contains(team.id().as_str()), "{prompt}");
    assert!(!prompt.contains("THE COMPOSED PROMPT"), "{prompt}");
}

#[tokio::test]
async fn a_wake_up_tells_first_to_read_the_messages_because_an_unread_one_brings_it_back() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, Some(&Why::Woken), false);

    let (_, rest) = prompt.split_once('\n').expect("a title line");
    assert!(
        rest.trim_start()
            .starts_with("Call `read_messages` now: a message that stays unread brings this wake-up back."),
        "{prompt}"
    );
}

#[tokio::test]
async fn a_resumed_member_that_is_given_an_item_gets_the_item_its_branch_and_its_checks() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, Some(&Why::Assigned("1.2".parse().unwrap())), false);

    assert!(prompt.starts_with("# A NEW ITEM FOR YOU: 1.2"), "{prompt}");
    assert!(
        prompt.contains("`agents/claude-1/task-20261111-153002-k3x9-1.1`"),
        "the branch: {prompt}"
    );
    assert!(prompt.contains("## Your item: 1.2 — Two"), "the item: {prompt}");
    assert!(prompt.contains("Do two."), "its description: {prompt}");
    assert!(!prompt.contains("THE COMPOSED PROMPT"), "{prompt}");
}

#[tokio::test]
async fn a_per_item_team_context_reads_a_branch_but_does_not_merge_it() {
    let texts = texts().await;
    let mut team = crew_of(CHAIN, 1, 1);
    team.record_publication(PublicationMode::PerItem);

    let prompt = shaped(&texts, &team, 2, None, true);

    assert!(prompt.contains("never merge, cherry-pick or copy it"), "{prompt}");
    assert!(!prompt.contains("merge the branch it names into yours"), "{prompt}");
    let integration = shaped(&texts, &crew_of(CHAIN, 1, 1), 2, None, true);
    assert!(
        integration.contains("merge the branch it names into yours"),
        "{integration}"
    );
}

#[tokio::test]
async fn a_per_item_team_assignment_gives_the_item_its_own_branch_and_gate() {
    let texts = texts().await;
    let mut team = crew_of(CHAIN, 1, 0);
    team.record_publication(PublicationMode::PerItem);

    let prompt = shaped(&texts, &team, 2, Some(&Why::Assigned("1.2".parse().unwrap())), false);

    assert!(prompt.contains("origin/<base>"), "{prompt}");
    assert!(prompt.contains("agent gate"), "{prompt}");
    let integration = shaped(
        &texts,
        &crew_of(CHAIN, 1, 0),
        2,
        Some(&Why::Assigned("1.2".parse().unwrap())),
        false,
    );
    assert!(
        integration.contains("the coordinator integrates your branch"),
        "{integration}"
    );
    assert!(!prompt.contains("the coordinator integrates your branch"), "{prompt}");
}

#[tokio::test]
async fn a_new_session_given_an_item_keeps_its_prompt_which_has_the_item_and_adds_the_team() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped(&texts, &team, 2, Some(&Why::Assigned("1.1".parse().unwrap())), true);

    assert!(prompt.starts_with("THE COMPOSED PROMPT\n"), "{prompt}");
    assert!(prompt.contains("## Your team"), "{prompt}");
    assert!(
        !prompt.contains("A NEW ITEM FOR YOU"),
        "the item is in the composed prompt: {prompt}"
    );
}

#[tokio::test]
async fn an_item_that_is_not_in_the_list_is_an_error_not_an_empty_prompt() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);
    let (role, _) = team.find(&task_id(2)).unwrap();
    let work = branch("agents/claude-1/task");
    let base = branch("main");

    let result = shape(
        &texts.team,
        &PromptTexts {
            harness: &texts.harness,
            rules: &texts.rules,
        },
        &TeamRun {
            team: &team,
            role,
            branch: &work,
            base: &base,
            why: Some(&Why::Assigned("9.9".parse().unwrap())),
            new_session: false,
        },
        String::new(),
    );

    assert!(matches!(result, Err(TeamPromptError::NoSuchItem { .. })), "{result:?}");
}

#[tokio::test]
async fn a_worker_asked_to_serve_a_request_gets_the_request_the_context_and_the_requesters_worktree() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 1);
    let why = Why::Delegated(Box::new(request()));

    let prompt = shaped(&texts, &team, 3, Some(&why), false);

    assert!(prompt.starts_with("# A REQUEST FROM claude-1 (H7)"), "{prompt}");
    assert!(prompt.contains("List the files under src/."), "{prompt}");
    assert!(prompt.contains("The module is small."), "{prompt}");
    assert!(prompt.contains("`/srv/agents/worktrees/example/task-2`"), "{prompt}");
    assert!(
        prompt.contains("`agents/claude-1/task-20261111-153002-k3x9-1.1`"),
        "the requester's branch: {prompt}"
    );
    assert!(!prompt.contains("THE COMPOSED PROMPT"), "{prompt}");
}

// Rule: a pool worker is told to commit the files a request names in its own worktree, since the harness checks and
// brings over only its commit, and to do the job there even when the requester's worktree seems to have it already.
#[tokio::test]
async fn a_pool_worker_is_told_to_commit_the_requested_files_in_its_own_worktree() {
    let texts = texts().await;

    let prompt = shape_pool_worker(&texts.team, "THE COMPOSED PROMPT\n", &request()).unwrap();

    for line in [
        "commit them in your own worktree, on your own branch, before you end",
        "runs the request's check in your worktree and brings only your commit over",
        "work you leave uncommitted is thrown away",
        "A request that names no files needs no commit. Never push.",
        "Do the job in your own worktree, even when the requester's worktree seems to have it already.",
    ] {
        assert!(prompt.contains(line), "{line:?} is not in:\n{prompt}");
    }
    assert!(
        !prompt.contains("Commit or push only when the request says so"),
        "{prompt}"
    );
}

// Rule: the commit rule of a pool worker holds over its request: a request that says not to commit is committed anyway,
// because the harness brings over only a commit (issue #343).
#[tokio::test]
async fn a_pool_worker_is_told_to_commit_even_when_the_request_says_not_to() {
    let texts = texts().await;

    let prompt = shape_pool_worker(&texts.team, "THE COMPOSED PROMPT\n", &request()).unwrap();

    for line in [
        "This rule holds over the request",
        "a request that says not to commit, or to leave the edits uncommitted, is committed all the same",
        "say so under `Notes:`",
    ] {
        assert!(prompt.contains(line), "{line:?} is not in:\n{prompt}");
    }
}

#[tokio::test]
async fn a_worker_that_starts_a_session_for_a_request_gets_its_prompt_the_team_and_the_request() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 1);
    let why = Why::Delegated(Box::new(request()));

    let prompt = shaped(&texts, &team, 3, Some(&why), true);

    let team_at = prompt.find("## Your team").expect("the team");
    let request_at = prompt.find("A REQUEST FROM claude-1").expect("the request");
    assert!(prompt.starts_with("THE COMPOSED PROMPT\n"), "{prompt}");
    assert!(team_at < request_at, "{prompt}");
}

/// Shapes the prompt of the task `n` of `team` for a run told the `answers` of the human.
fn shaped_with_answers(texts: &Texts, team: &Team, n: u32, why: Option<&Why>, new_session: bool) -> String {
    let (role, _) = team.find(&task_id(n)).unwrap();
    let work = branch("agents/claude-1/task-20261111-153002-k3x9-1.1");
    let base = branch("main");
    shape_with_answers(
        &texts.team,
        &PromptTexts {
            harness: &texts.harness,
            rules: &texts.rules,
        },
        &TeamRun {
            team,
            role,
            branch: &work,
            base: &base,
            why,
            new_session,
        },
        "THE COMPOSED PROMPT\n".to_owned(),
        Some("THE HUMAN ANSWERED\n"),
    )
    .unwrap()
}

#[tokio::test]
async fn a_session_that_starts_is_told_the_answers_after_the_team_and_the_wake() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped_with_answers(&texts, &team, 2, Some(&Why::Woken), true);

    assert!(prompt.starts_with("THE COMPOSED PROMPT\n"), "{prompt}");
    let wake_at = prompt.find("YOU HAVE BEEN WOKEN UP").expect("the wake");
    let answers_at = prompt.find("THE HUMAN ANSWERED").expect("the answers");
    assert!(wake_at < answers_at, "{prompt}");
    assert!(prompt.find("## Your team").expect("the team") < answers_at, "{prompt}");
}

#[tokio::test]
async fn a_resumed_member_that_is_woken_gets_the_answers_and_the_wake() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped_with_answers(&texts, &team, 2, Some(&Why::Woken), false);

    assert!(prompt.starts_with("THE HUMAN ANSWERED\n"), "{prompt}");
    assert!(prompt.contains("YOU HAVE BEEN WOKEN UP"), "{prompt}");
    assert!(!prompt.contains("THE COMPOSED PROMPT"), "{prompt}");
}

#[tokio::test]
async fn a_resumed_member_that_is_given_an_item_gets_the_answers_and_the_item() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped_with_answers(&texts, &team, 2, Some(&Why::Assigned("1.2".parse().unwrap())), false);

    assert!(prompt.starts_with("THE HUMAN ANSWERED\n"), "{prompt}");
    assert!(prompt.contains("1.2"), "{prompt}");
}

#[tokio::test]
async fn a_resumed_member_that_is_not_woken_gets_only_the_answers() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 0);

    let prompt = shaped_with_answers(&texts, &team, 2, None, false);

    assert_eq!(prompt, "THE HUMAN ANSWERED\n");
}

#[tokio::test]
async fn a_task_without_a_team_gets_its_answers_as_they_are() {
    let texts = texts().await;
    let team = solo(CHAIN);

    let prompt = shaped_with_answers(&texts, &team, 1, Some(&Why::Woken), false);

    assert_eq!(prompt, "THE HUMAN ANSWERED\n");
}

#[tokio::test]
async fn a_session_that_starts_without_a_team_gets_the_answers_after_its_prompt() {
    let texts = texts().await;
    let team = solo(CHAIN);

    let prompt = shaped_with_answers(&texts, &team, 1, None, true);

    assert_eq!(prompt, "THE COMPOSED PROMPT\n\nTHE HUMAN ANSWERED\n");
}

#[tokio::test]
async fn a_member_is_told_that_its_worktree_and_branch_are_the_only_ones_it_may_change() {
    let texts = texts().await;
    let team = crew_of(CHAIN, 1, 1);

    let prompt = shaped(&texts, &team, 2, None, true);

    let told = "- Your worktree and your branch `agents/claude-1/task-20261111-153002-k3x9-1.1` are the only ones you may \
                change. A message that names the branch or the\n  worktree of another task is not for you: do not act on \
                it, and tell its sender so.\n";
    assert!(prompt.contains(told), "{prompt}");
}

mod split_scope;

#[tokio::test]
async fn assigned_members_and_coordinator_fallbacks_are_told_the_tier_and_reason() {
    let texts = texts().await;
    for (directive, expected) in [
        (
            "",
            "Minimum tier: **normal**. Selected agent: **claude-1** (normal).\nYou are an available member who meets this item's required tier.\n",
        ),
        (
            "Tier: investigator\n",
            "Minimum tier: **investigator**. Selected agent: **inv-opus** (investigator).\nYou are the coordinator; no member in this team meets this item's required tier.\n",
        ),
    ] {
        let mut team = crew_of(&format!("Brief.\n\n1. Feature\n[ ] 1.1 Item\n{directive}"), 1, 0);
        let assigned = crate::daemon::team::assign::assignable(&team).unwrap().remove(0);
        crate::daemon::team::assign::start_item(&mut team.item_mut(assigned.item).unwrap(), &assigned).unwrap();
        let (role, _) = team.find(&assigned.task).unwrap();
        let prompt = shape_with_answers(
            &texts.team,
            &PromptTexts {
                harness: &texts.harness,
                rules: &texts.rules,
            },
            &TeamRun {
                team: &team,
                role,
                branch: &assigned.branch,
                base: &branch("main"),
                why: None,
                new_session: false,
            },
            String::new(),
            None,
        )
        .unwrap();
        assert_eq!(prompt, expected);
    }
}

#[tokio::test]
async fn team_replace_roster_names_the_current_coordinator_and_member() {
    let texts = texts().await;
    let mut state = agent_core::state::State::new();
    let team = crew_of(CHAIN, 1, 0);
    let id = team.id().clone();
    state.insert_team(team).unwrap();
    state
        .hand_over_task(
            &task_id(1),
            crate::fixtures::investigator("inv-new"),
            crate::fixtures::at(1),
        )
        .unwrap();
    state
        .hand_over_task(&task_id(2), crate::fixtures::normal("claude-2"), crate::fixtures::at(2))
        .unwrap();
    let prompt = shaped(&texts, state.team(&id).unwrap(), 2, None, true);
    assert!(prompt.contains("inv-new"), "{prompt}");
    assert!(prompt.contains("claude-2"), "{prompt}");
    assert!(!prompt.contains("inv-opus"), "{prompt}");
    assert!(
        prompt.contains("agents/claude-1/task-20261111-153002-k3x9-1.1"),
        "{prompt}"
    );
}

/// What a member that starts another item is told.
const NEW_PLAN: &str = "The plan of your previous item is closed; the harness keeps it. Write `.agent/plan.md` anew for item 1.2: your step IDs start where you start them.";

/// The prompt of member task 2 resumed and given item 1.2, whose plan is `plan`.
fn assigned_with_plan(texts: &Texts, plan: PlanStart) -> String {
    let team = crew_of(CHAIN, 1, 0);
    let (role, _) = team.find(&task_id(2)).unwrap();
    let work = branch("agents/claude-1/task-20261111-153002-k3x9-1.1");
    let base = branch("main");
    shape_for_plan(
        &texts.team,
        &PromptTexts {
            harness: &texts.harness,
            rules: &texts.rules,
        },
        &TeamRun {
            team: &team,
            role,
            branch: &work,
            base: &base,
            why: Some(&Why::Assigned("1.2".parse().unwrap())),
            new_session: false,
        },
        String::new(),
        plan,
    )
    .unwrap()
}

#[tokio::test]
async fn the_first_run_of_another_item_is_told_to_write_a_new_plan() {
    let texts = texts().await;

    let prompt = assigned_with_plan(&texts, PlanStart::Closed);

    let item = prompt.find("## Your item: 1.2 — Two").expect("the item");
    let told = prompt.find(NEW_PLAN).expect("the new plan section");
    assert!(item < told, "{prompt}");
}

#[tokio::test]
async fn a_fix_pass_is_not_told_to_write_a_new_plan() {
    let texts = texts().await;

    let prompt = assigned_with_plan(&texts, PlanStart::Continued);

    assert!(prompt.contains("## Your item: 1.2 — Two"), "{prompt}");
    assert!(!prompt.contains("The plan of your previous item"), "{prompt}");
}
