//! A pull request of a per-item team whose branch no task of the crew has out is left alone with a warning, and the
//! pull requests behind it are still looked at.

use std::sync::Arc;

use agent_core::ids::TeamId;
use agent_core::state::{ItemPhase, MergeMode, PullRequest};

use super::Pulls;
use super::rig::{PARALLEL, Rig, investigator, normal};
use crate::daemon::owner::fixture::Daemon;

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A branch named like the branch of a member's item, but of a task that is not in the crew.
const STRANGER_BRANCH: &str = "agents/stranger/task-20990101-000000-zzzz-1.1";

/// The pull request of an item that is in review or approved.
fn pull_of(phase: &ItemPhase) -> Option<&PullRequest> {
    match phase {
        ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => Some(pr),
        ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. } | ItemPhase::Done { .. } => None,
    }
}

/// The pull request branch of item `id` of `team`, once it is in review or approved.
fn review_branch(rig: &Rig, team: &TeamId, id: &str) -> String {
    let state = rig.state();
    let item = state.team(team).unwrap().item(id.parse().unwrap()).unwrap();
    let pr = pull_of(item.phase()).unwrap_or_else(|| panic!("item {id} has no open pull request: {:?}", item.phase()));
    pr.branch.to_string()
}

/// A per-item team with items 1.1 and 2.1 in review on their own pull requests, stopped, whose saved state names the
/// branch of item 1.1 as `STRANGER_BRANCH`. Returns the rig, the team and the real branch of item 2.1.
async fn team_with_one_unowned_pull_request() -> (Rig, TeamId, String) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;
    let (team, _tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.state_where("both items have a pull request", |state| {
        state.team(&team).is_some_and(|team| {
            ["1.1", "2.1"].iter().all(|id| {
                team.item(id.parse().unwrap())
                    .is_some_and(|item| pull_of(item.phase()).is_some())
            })
        })
    })
    .await;
    rig.stop().await.unwrap();
    let first = review_branch(&rig, &team, "1.1");
    let second = review_branch(&rig, &team, "2.1");
    let saved = std::fs::read_to_string(rig.home.state_file()).unwrap();
    std::fs::write(rig.home.state_file(), saved.replace(&first, STRANGER_BRANCH)).unwrap();
    (rig, team, second)
}

// Rule: no task of the crew has the branch of an unowned pull request out, so nothing publishes it: `pr_publisher`
// names no publisher (and never the lead), while the pull request of a member of the crew names that member.
#[tokio::test]
async fn an_unowned_pull_request_has_no_publisher_and_an_owned_one_names_its_member() {
    let (rig, team, owned_branch) = team_with_one_unowned_pull_request().await;
    let mut daemon = Daemon::new(&rig.state(), None);
    daemon.home = rig.home.clone();
    let (owner, _sinks) = daemon.bare_owner().await;
    let state = owner.parts.state.team(&team).unwrap();
    let pull = |id: &str| {
        pull_of(state.item(id.parse().unwrap()).unwrap().phase())
            .unwrap()
            .clone()
    };

    let foreign = owner.pr_publisher(&team, &pull("1.1")).unwrap();
    let member = owner.pr_publisher(&team, &pull("2.1")).unwrap();

    assert!(foreign.is_none(), "a pull request of no crew task got a publisher");
    let member = member.expect("the pull request of a member has a publisher");
    assert!(
        owned_branch.contains(member.task.as_str()),
        "{owned_branch} / {}",
        member.task
    );
}

// Rule: the refresh of the descriptions skips a pull request nobody publishes and goes on to the next one, which it
// reads from GitHub; the unowned one is not read.
#[tokio::test]
async fn the_refresh_skips_an_unowned_pull_request_and_goes_on_to_the_next() {
    let (rig, team, owned_branch) = team_with_one_unowned_pull_request().await;
    let mut daemon = Daemon::new(&rig.state(), None);
    daemon.home = rig.home.clone();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let prompts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&prompts, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&prompts, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    let pulls_of = rig.github.pulls();
    let number_of = |branch: &str| pulls_of.iter().find(|pull| pull.head == branch).unwrap().number;
    let owned_number = number_of(&owned_branch);
    let unowned_number = pulls_of.iter().find(|pull| pull.number != owned_number).unwrap().number;
    let reads = |number: u32| {
        rig.github
            .calls("GET", &format!("/repos/octo/example/pulls/{number}"))
            .len()
    };
    let (owned_before, unowned_before) = (reads(owned_number), reads(unowned_number));

    owner.refresh_descriptions(&pulls, &team).await.unwrap();

    assert!(
        reads(owned_number) > owned_before,
        "the pull request after the unowned one was not read"
    );
    assert_eq!(
        reads(unowned_number),
        unowned_before,
        "the unowned pull request was read"
    );
}
