//! Publications whose branches share the same tip are folded into one pull request; a publication whose tip is the head
//! commit of an open PR branch of the team is dropped.

use agent_core::ids::TaskId;
use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::ItemPhase;
use agent_core::state::MergeMode;
use agent_core::state::State;
use agent_core::status::TaskStatus;

use agent_runtime::history::Reader;

use super::fake_github::SLUG;
use super::rig::git;
use super::rig::{Rig, investigator, normal};

/// Two items that do not wait for each other: 1.1 is the coordinator's, the only agent of its tier, and 2.1 the
/// member's, so that the branch of the coordinator's item is planned before the team branch.
const LEAD_ITEM_FIRST: &str = "\
Build the things.

1. First
[ ] 1.1 Lead work
Tier: investigator

2. Second
[ ] 2.1 Member work
";

/// The run of the coordinator after the member delivered `MEMBER_ITEM`: it starts the team branch at the member's tip
/// and moves the branch of its own item, which the worktree has out, to the same commit.
const BOTH_AT_MEMBER_TIP: &str = r#"set -eu
item=$(git symbolic-ref --short HEAD)
member=$(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-MEMBER_ITEM')
git switch -q -c "${item%-*}" "$member"
git branch -f "$item" HEAD
"#;

/// The run of the coordinator after the member delivered `MEMBER_ITEM`: it commits its own work on the branch of its
/// item, then starts the team branch at the member's tip, so the two branches differ.
const APART_FROM_MEMBER_TIP: &str = r#"set -eu
item=$(git symbolic-ref --short HEAD)
member=$(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-MEMBER_ITEM')
echo 'Lead work' > lead-work.txt
git add lead-work.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Lead work'
git switch -q -c "${item%-*}" "$member"
"#;

/// The run of the coordinator that is sent back for its own item: it switches to the branch of that item, which holds
/// its own commit, so that its gate runs there.
const ON_ITEM_BRANCH: &str = r#"set -eu
git switch -q "$(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/inv-lead/*-2.1')"
"#;

/// What a coordinator and a member published at once.
struct Published {
    /// The coordinator's task.
    lead: TaskId,
    /// The state after three looks at the first pull request.
    state: State,
    /// The heads of the pull requests opened, in order.
    opened: Vec<String>,
    /// The rows of the `publish` decisions about branches with the same tip.
    folds: Vec<LogEntry>,
}

/// Runs a coordinator and a member on `items`, which do not wait for each other. The coordinator sleeps first, then
/// runs `scripts` one run each, the first once the member delivered `member_item`. The reviewers never answer, so every
/// pull request stays open while the daemon looks at the team three more times after `wanted` pull requests opened.
async fn publish_at_once(items: &str, member_item: &str, scripts: &[&str], wanted: usize) -> Published {
    let held = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";
    let runs: Vec<String> = (0..scripts.len()).map(|run| format!("script:run{run}")).collect();
    // The agents of the rig live as long as the test.
    let lead_actions: &'static str = format!("sleep,{}", runs.join(",")).leak();
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", lead_actions),
            normal("claude-1", "work"),
            investigator("inv-r1", held),
            investigator("inv-r2", held),
        ],
        5,
        true,
    )
    .await;
    // The rows of decisions are written at `debug`.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[log]\nlevel = \"debug\"\n")).unwrap();
    let directory = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&directory).unwrap();
    for (run, script) in scripts.iter().enumerate() {
        std::fs::write(
            directory.join(format!("run{run}.sh")),
            script.replace("MEMBER_ITEM", member_item),
        )
        .unwrap();
    }
    rig.start().await;
    let (_id, tasks) = rig
        .run(&["inv-lead", "claude-1"], items, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let lead = tasks[0].clone();

    let pulls = format!("/repos/{SLUG}/pulls");
    rig.wait_for("the pull requests are opened", || {
        rig.github.calls("POST", &pulls).len() >= wanted
    })
    .await;
    let pull = format!("{pulls}/1");
    // A look reads the open pull request once or twice before it publishes, so the seventh read comes after three whole looks.
    let reads = rig.github.calls("GET", &pull).len();
    rig.wait_for("three looks at the team", || {
        rig.github.calls("GET", &pull).len() >= reads + 7
    })
    .await;
    let state = rig.state_where("the state after the looks", |_| true).await;
    rig.stop().await.unwrap();

    let opened = rig
        .github
        .calls("POST", &pulls)
        .iter()
        .map(|call| call.json()["head"].as_str().unwrap().to_owned())
        .collect();
    let folds = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                && row.fields()["result"]
                    .to_string()
                    .contains("same tip as another branch")
        })
        .collect();
    Published {
        lead,
        state,
        opened,
        folds,
    }
}

/// The branch of the pull request of `item` in `state`, when it is in review.
fn reviewed_on(state: &State, item: &str) -> Option<String> {
    state.teams().iter().find_map(|team| {
        team.item(item.parse().unwrap())
            .and_then(|progress| match progress.phase() {
                ItemPhase::InReview { pr, .. } => Some(pr.branch.to_string()),
                _ => None,
            })
    })
}

// Rule (R1, R3, R5): two rounds open at once whose branches point at one commit get one pull request, on the team branch,
// with the items of both, and the fold is logged once.
#[tokio::test]
async fn two_rounds_at_the_same_tip_produce_one_pr_on_the_team_branch() {
    let published = publish_at_once(INDEPENDENT_ITEMS, "1.1", &[BOTH_AT_MEMBER_TIP], 1).await;

    let team_branch = format!("agents/inv-lead/{}", published.lead);
    assert_eq!(
        published.opened,
        std::slice::from_ref(&team_branch),
        "{:#?}",
        published.folds
    );
    assert_eq!(reviewed_on(&published.state, "1.1"), Some(team_branch.clone()));
    assert_eq!(reviewed_on(&published.state, "2.1"), Some(team_branch.clone()));
    assert_eq!(published.folds.len(), 1, "{:#?}", published.folds);
    let input = published.folds[0].fields()["input"].to_string();
    assert!(
        input.contains("items=2.1") && input.contains(&format!("into={team_branch}")),
        "{input}"
    );
}

// Rule (R1): the team branch is kept also when the branch of the coordinator's item is planned before it.
#[tokio::test]
async fn the_team_branch_is_kept_when_another_branch_at_its_tip_is_planned_first() {
    let published = publish_at_once(LEAD_ITEM_FIRST, "2.1", &[BOTH_AT_MEMBER_TIP], 1).await;

    let team_branch = format!("agents/inv-lead/{}", published.lead);
    assert_eq!(
        published.opened,
        std::slice::from_ref(&team_branch),
        "{:#?}",
        published.folds
    );
    assert_eq!(reviewed_on(&published.state, "1.1"), Some(team_branch.clone()));
    assert_eq!(reviewed_on(&published.state, "2.1"), Some(team_branch));
}

// Rule (R6): two rounds open at once whose branches differ by one commit get two pull requests, open together: the second
// does not wait for the first to merge.
#[tokio::test]
async fn two_rounds_at_different_tips_produce_two_prs() {
    let published = publish_at_once(INDEPENDENT_ITEMS, "1.1", &[APART_FROM_MEMBER_TIP, ON_ITEM_BRANCH], 2).await;

    let team_branch = format!("agents/inv-lead/{}", published.lead);
    let item_branch = format!("{team_branch}-2.1");
    let mut opened = published.opened.clone();
    opened.sort();
    assert_eq!(opened, [team_branch.clone(), item_branch.clone()]);
    assert_eq!(reviewed_on(&published.state, "1.1"), Some(team_branch));
    assert_eq!(reviewed_on(&published.state, "2.1"), Some(item_branch));
    assert_eq!(published.folds.len(), 0, "{:#?}", published.folds);
}

/// Two items that do not wait for each other: 1.1 is the member's, and 2.1 is the coordinator's, the only agent of its tier.
const INDEPENDENT_ITEMS: &str = "\
Build the things.

1. First
[ ] 1.1 Member work

2. Second
[ ] 2.1 Lead work
Tier: investigator
";

/// The run of the coordinator after the member delivered 1.1: it puts the member's work on the team branch and leaves the
/// branch of 2.1, which the worktree has out, where it started.
const JOIN_ON_TEAM_BRANCH: &str = r#"set -eu
item=$(git symbolic-ref --short HEAD)
member=$(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-1.1')
git switch -q -c "${item%-2.1}" "$member"
"#;

/// The run of the coordinator that is sent back for 2.1, which has no commit: it moves the branch of 2.1 to the tip of the
/// team branch, whose pull request is open.
const ITEM_AT_TEAM_TIP: &str = r#"set -eu
item=$(git symbolic-ref --short HEAD)
git merge -q --ff-only "${item%-2.1}"
"#;

// Rule (R2, R7): a branch whose tip is the tip of an open pull request of the team gets no pull request of its own, also when
// it is the only one to open, and the decision is logged once however often the daemon looks at the team.
#[tokio::test]
async fn an_item_at_the_tip_of_an_open_pull_request_is_not_published_and_is_logged_once() {
    // The reviewers are never released: 1.1 stays in review.
    let held = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:join,script:same"),
            normal("claude-1", "work"),
            investigator("inv-r1", held),
            investigator("inv-r2", held),
        ],
        5,
        true,
    )
    .await;
    // The rows of decisions are written at `debug`.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[log]\nlevel = \"debug\"\n")).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("join.sh"), JOIN_ON_TEAM_BRANCH).unwrap();
    std::fs::write(scripts.join("same.sh"), ITEM_AT_TEAM_TIP).unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            INDEPENDENT_ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let task = &tasks[0];
    let team_branch = format!("agents/inv-lead/{task}");
    let item_branch = format!("{team_branch}-2.1");

    // The third run of the coordinator has ended: 2.1 is ready to be published while 1.1 is in review.
    let state = rig
        .state_where("the coordinator to have finished 2.1", |state| {
            state
                .find_task(task)
                .is_some_and(|found| found.member.status() == TaskStatus::Waiting && found.member.runs().len() == 3)
        })
        .await;
    let lead = rig.worktree(task);
    assert_eq!(
        git(&lead, &["rev-parse", &item_branch]),
        git(&lead, &["rev-parse", &team_branch])
    );
    let phase = |item: &str| state.team(&id).unwrap().item(item.parse().unwrap()).unwrap().phase();
    assert!(
        matches!(phase("1.1"), ItemPhase::InReview { pr, .. } if pr.branch.as_str() == team_branch),
        "{:?}",
        phase("1.1")
    );

    // A look reads the open pull request once or twice before it publishes, so the seventh read comes after three whole looks.
    let pull = format!("/repos/{SLUG}/pulls/1");
    let reads = rig.github.calls("GET", &pull).len();
    rig.wait_for("three looks at the team", || {
        rig.github.calls("GET", &pull).len() >= reads + 7
    })
    .await;
    rig.stop().await.unwrap();

    let opened: Vec<String> = rig
        .github
        .calls("POST", &format!("/repos/{SLUG}/pulls"))
        .iter()
        .map(|call| call.json()["head"].as_str().unwrap().to_owned())
        .collect();
    let dropped: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                && row.fields()["result"]
                    .to_string()
                    .contains("same tip as another branch")
        })
        .collect();
    assert_eq!(opened, [team_branch], "rows of the decision: {dropped:#?}");
    assert_eq!(dropped.len(), 1, "{dropped:#?}");
    let input = dropped[0].fields()["input"].to_string();
    assert!(input.contains("items=2.1"), "{input}");
}

// Rule (R3): a look at a moved publication tip re-arms its earlier same-tip decision.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the end-to-end fixture moves the item tip away and back between looks and asserts both decision rows"
)]
async fn a_same_tip_publication_is_logged_again_after_its_tip_moves_away_and_back() {
    // The reviewers are never released: 1.1 stays in review.
    let held = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:join,script:same,script:return"),
            normal("claude-1", "work"),
            investigator("inv-r1", held),
            investigator("inv-r2", held),
        ],
        5,
        true,
    )
    .await;
    // The rows of decisions are written at `debug`.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[log]\nlevel = \"debug\"\n")).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("join.sh"), JOIN_ON_TEAM_BRANCH).unwrap();
    std::fs::write(scripts.join("same.sh"), ITEM_AT_TEAM_TIP).unwrap();
    // After the owner observes the changed item tip, it sends the lead back to its ungated branch.
    std::fs::write(
        scripts.join("return.sh"),
        r#"set -eu
item=$(git symbolic-ref --short HEAD)
git reset -q --hard "${item%-2.1}"
"#,
    )
    .unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            INDEPENDENT_ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let task = &tasks[0];
    let team_branch = format!("agents/inv-lead/{task}");
    let item_branch = format!("{team_branch}-2.1");

    // The third run of the coordinator has ended: 2.1 is ready to be published while 1.1 is in review.
    let state = rig
        .state_where("the coordinator to have finished 2.1", |state| {
            state
                .find_task(task)
                .is_some_and(|found| found.member.status() == TaskStatus::Waiting && found.member.runs().len() == 3)
        })
        .await;
    let lead = rig.worktree(task);
    assert_eq!(
        git(&lead, &["rev-parse", &item_branch]),
        git(&lead, &["rev-parse", &team_branch])
    );
    let phase = |item: &str| state.team(&id).unwrap().item(item.parse().unwrap()).unwrap().phase();
    assert!(
        matches!(phase("1.1"), ItemPhase::InReview { pr, .. } if pr.branch.as_str() == team_branch),
        "{:?}",
        phase("1.1")
    );

    let dropped_rows = || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .into_iter()
            .filter(|row| {
                row.event() == LogEvent::DecisionTaken
                    && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                    && row.fields()["result"]
                        .to_string()
                        .contains("same tip as another branch")
            })
            .collect::<Vec<_>>()
    };
    rig.wait_for("the first same-tip decision row", || !dropped_rows().is_empty())
        .await;
    assert_eq!(dropped_rows().len(), 1);

    // Move the idle lead off the item branch, then advance that branch alone. With no gate for its new tip,
    // the owner must read that tip and send the lead back before the fourth script restores the team tip.
    // Merely changing to a never-seen shared tip would already log: the regression is retaining the old tip
    // after a look at this publication no longer reads it.
    let original_tip = git(&lead, &["rev-parse", &item_branch]);
    git(&lead, &["switch", "-q", &team_branch]);
    let tree = git(&lead, &["rev-parse", &format!("{item_branch}^{{tree}}")]);
    let moved_tip = git(
        &lead,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            &tree,
            "-p",
            &original_tip,
            "-m",
            "Advance the item before returning to the team tip",
        ],
    );
    assert_ne!(moved_tip, original_tip);
    git(
        &lead,
        &[
            "update-ref",
            &format!("refs/heads/{item_branch}"),
            &moved_tip,
            &original_tip,
        ],
    );
    rig.state_where("the coordinator to have restored the shared tip", |state| {
        state
            .find_task(task)
            .is_some_and(|found| found.member.status() == TaskStatus::Waiting && found.member.runs().len() == 4)
    })
    .await;
    assert_eq!(git(&lead, &["rev-parse", &item_branch]), original_tip);
    rig.wait_for("the owner to have observed the moved item tip", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .iter()
            .any(|row| {
                row.event() == LogEvent::PublishOffBranch
                    && row.fields().get("tip").and_then(|value| value.as_str()) == Some(moved_tip.as_str())
            })
    })
    .await;

    // A look reads the open pull request once or twice before it publishes, so the seventh read comes after three whole looks.
    let pull = format!("/repos/{SLUG}/pulls/1");
    let reads = rig.github.calls("GET", &pull).len();
    rig.wait_for("three looks at the team", || {
        rig.github.calls("GET", &pull).len() >= reads + 7
    })
    .await;
    rig.stop().await.unwrap();

    let opened: Vec<String> = rig
        .github
        .calls("POST", &format!("/repos/{SLUG}/pulls"))
        .iter()
        .map(|call| call.json()["head"].as_str().unwrap().to_owned())
        .collect();
    let dropped: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                && row.fields()["result"]
                    .to_string()
                    .contains("same tip as another branch")
        })
        .collect();
    assert_eq!(opened, [team_branch], "rows of the decision: {dropped:#?}");
    assert_eq!(
        dropped.len(),
        2,
        "the second same-tip publish row is missing: {dropped:#?}"
    );
    let input = dropped[0].fields()["input"].to_string();
    assert!(input.contains("items=2.1"), "{input}");
}
