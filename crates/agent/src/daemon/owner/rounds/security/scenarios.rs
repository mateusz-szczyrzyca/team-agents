//! Security policy and threat-document launch contracts.

use super::*;
use crate::daemon::owner::Owner;
use crate::daemon::owner::round_state::rounds_for;
use crate::daemon::owner::rounds::PublishError;
use crate::daemon::owner::rounds::rig::{ONE, Rig, investigator, normal, open_store};
use crate::daemon::owner::rounds::security::DOCUMENT_BYTES;
use crate::daemon::owner::{MAX_RUNS, OwnerParts, Pulls};
use crate::daemon::team::Why;
use agent_core::decide::visible::RunPermit;
use agent_core::ids::{BranchName, ItemId, TaskId};
use agent_core::state::MergeMode;
use agent_core::state::{ItemPhase, PrNumber, PullRequest, State};
use agent_core::status::ReviewVerdict;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::team_prompts::TeamPrompts;
use agent_runtime::text_file::TextFileError;
use rand::{SeedableRng, rngs::StdRng};
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn no_check_starts_when_check_is_off() {
    let daemon = approved("off");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.clone();
    let mut look = Look::default();
    owner.ask_security_checks(&team_id(0), &mut look).await.unwrap();
    assert_eq!(owner.parts.state, before);
    assert!(!look.changed);
}

#[tokio::test]
async fn the_configured_agents_are_used_when_set() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-z]\ncli = \"claude\"\n");
    let path = daemon.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        config.replace("check = \"always\"", "check = \"always\"\nagents = [\"inv-z\"]"),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    assert_eq!(check.agent.as_ref().unwrap().as_str(), "inv-z");
}

#[tokio::test]
async fn the_document_is_copied_into_the_checkers_task_directory() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    let copy = daemon
        .home
        .task_dir(check.task.as_ref().unwrap())
        .join("security-threats.md");
    let copied = std::fs::read_to_string(copy);
    assert!(
        matches!(&copied, Ok(text) if text == "Read every changed path."),
        "{copied:?}"
    );
}

#[tokio::test]
async fn a_missing_document_starts_no_run() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.clone();
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert_eq!(owner.parts.state, before);
}

#[tokio::test]
async fn the_checker_is_not_a_crew_member_nor_a_reviewer_of_the_last_pass() {
    for (name, number) in [("inv-opus", 1), ("inv-codex", 4)] {
        let daemon = approved("always");
        daemon.configure(&format!("[investigators.{name}]\ncli = \"claude\"\n"));
        let path = daemon.home.config_file();
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            config.replace(
                "check = \"always\"",
                &format!("check = \"always\"\nagents = [\"{name}\"]"),
            ),
        )
        .unwrap();
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let (_, mut member) = owner.parts.state.find_task_mut(&task(number)).unwrap();
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
        let before = owner.parts.state.clone();
        owner
            .ask_security_checks(&team_id(0), &mut Look::default())
            .await
            .unwrap();
        assert_eq!(owner.parts.state, before, "{name}");
    }
}

#[tokio::test]
async fn a_settled_check_of_the_reviewed_tip_is_not_started_again() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let checker = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .security
        .as_ref()
        .unwrap()
        .task
        .clone()
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&checker).unwrap();
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
    }
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        let mut check = item.security.clone().unwrap();
        check.state = SecurityState::Passed;
        item.set_security_check(check);
    }
    let before = owner.parts.state.clone();
    let reasons = owner.reasons.clone();
    let mut look = Look::default();
    let result = owner.ask_security_checks(&team_id(0), &mut look).await;
    assert!(matches!(&result, Ok(())), "{result:?}");
    assert_eq!(owner.parts.state, before);
    assert_eq!(owner.reasons, reasons);
    assert!(!look.changed);
}

#[tokio::test]
async fn security_merge_waits_for_a_verdict_of_the_reviewed_tip() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let id = "1.1".parse().unwrap();
    let tip = "0123456789012345678901234567890123456789".parse().unwrap();
    assert!(!owner.security_merge_ready(&team_id(0), &[id], &tip));
    for (state, expected) in [
        (SecurityState::Running, false),
        (SecurityState::Passed, true),
        (SecurityState::Allowed, true),
        (SecurityState::Skipped, true),
        (SecurityState::Blocked, false),
        (SecurityState::Refused, false),
        (
            SecurityState::AskingHuman {
                question: std::num::NonZeroU32::MIN,
            },
            false,
        ),
    ] {
        owner
            .parts
            .state
            .team_mut(&team_id(0))
            .unwrap()
            .item_mut(id)
            .unwrap()
            .set_security_check(agent_core::state::SecurityCheckState {
                tip: tip.clone(),
                task: None,
                agent: None,
                state: state.clone(),
                fix_passes: None,
            });
        assert_eq!(
            owner.security_merge_ready(&team_id(0), &[id], &tip),
            expected,
            "{state:?}"
        );
        let other = "1123456789012345678901234567890123456789".parse().unwrap();
        assert!(!owner.security_merge_ready(&team_id(0), &[id], &other), "{state:?}");
    }
}

#[tokio::test]
async fn security_merge_does_not_wait_when_checks_are_off() {
    let daemon = approved("off");
    let (owner, _sinks) = daemon.bare_owner().await;
    assert!(owner.security_merge_ready(
        &team_id(0),
        &["1.1".parse().unwrap()],
        &"0123456789012345678901234567890123456789".parse().unwrap(),
    ));
}

/// The checker of item `item`, which must have one.
pub(super) fn checker_of(owner: &Owner, item: &str) -> TaskId {
    owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item(item.parse().unwrap())
        .unwrap()
        .security
        .as_ref()
        .unwrap()
        .task
        .clone()
        .unwrap()
}

/// Configures the single investigator `name` as the security checker of the team.
pub(super) fn configure_only_agent(daemon: &Daemon, name: &str) {
    daemon.configure(&format!("[investigators.{name}]\ncli = \"claude\"\n"));
    let path = daemon.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        config.replace(
            "check = \"always\"",
            &format!("check = \"always\"\nagents = [\"{name}\"]"),
        ),
    )
    .unwrap();
}

/// Approves item 1.2 on the pull request of item 1.1 of the approved fixture, with the same reviews.
pub(super) fn approve_second_item(state: &mut State) {
    let id: ItemId = "1.2".parse().unwrap();
    let branch: BranchName = "security-topic".parse().unwrap();
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::new(1).unwrap()),
        branch: branch.clone(),
        opened_at: at(1),
    };
    let mut team = state.team_mut(&team_id(0)).unwrap();
    team.open_round("round-20261219-090002-test".parse().unwrap(), Some(id), at(0))
        .unwrap();
    team.advance_item(
        id,
        ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch,
        },
    )
    .unwrap();
    team.advance_item(
        id,
        ItemPhase::InReview {
            pr: pr.clone(),
            reviews: vec![crate::fixtures::review("inv-codex", 4)],
        },
    )
    .unwrap();
    let reviews = {
        let mut item = team.item_mut(id).unwrap();
        item.submit_review(&task(4), ReviewVerdict::Approve, at(2)).unwrap();
        let ItemPhase::InReview { reviews, .. } = item.phase() else {
            panic!("review phase")
        };
        reviews.clone()
    };
    team.advance_item(id, ItemPhase::Approved { pr, reviews }).unwrap();
}

#[tokio::test]
async fn a_security_checker_runs_in_the_round_of_its_check() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let checker = checker_of(&owner, "1.1");
    let round = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id()
        .clone();
    let rounds = rounds_for(&owner.parts.state, &checker, Some(&Why::Security)).unwrap();
    assert_eq!(rounds, vec![round]);
    assert_eq!(
        owner.run_permit_of(&checker, &rounds).await.unwrap(),
        RunPermit::Allowed
    );
}

#[tokio::test]
async fn a_document_of_exactly_the_limit_is_copied() {
    let daemon = approved("always");
    std::fs::write(daemon.home.root().join("threats.md"), vec![b'a'; DOCUMENT_BYTES]).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let copy = std::fs::read(
        daemon
            .home
            .task_dir(&checker_of(&owner, "1.1"))
            .join("security-threats.md"),
    );
    assert!(matches!(&copy, Ok(bytes) if bytes.len() == DOCUMENT_BYTES), "{copy:?}");
}

#[tokio::test]
async fn a_document_one_byte_over_the_limit_starts_no_run() {
    let daemon = approved("always");
    std::fs::write(daemon.home.root().join("threats.md"), vec![b'a'; DOCUMENT_BYTES + 1]).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.clone();
    let result = owner.ask_security_checks(&team_id(0), &mut Look::default()).await;
    assert!(
        matches!(
            &result,
            Err(PublishError::SecurityDocument {
                source: TextFileError::TooLarge { limit },
                ..
            }) if *limit == DOCUMENT_BYTES
        ),
        "{result:?}"
    );
    assert_eq!(owner.parts.state, before);
}

#[tokio::test]
async fn a_document_that_is_not_utf8_starts_no_run() {
    let daemon = approved("always");
    std::fs::write(daemon.home.root().join("threats.md"), [0xff_u8, 0xfe]).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.clone();
    let result = owner.ask_security_checks(&team_id(0), &mut Look::default()).await;
    assert!(
        matches!(
            &result,
            Err(PublishError::SecurityDocument {
                source: TextFileError::NotUtf8(_),
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(owner.parts.state, before);
}

#[tokio::test]
async fn the_merge_waits_for_the_security_check_of_the_reviewed_tip() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (pr, items) = owner.approved_pull_requests(&team_id(0)).into_iter().next().unwrap();
    let publisher = owner.pr_publisher(&team_id(0), &pr).unwrap().unwrap();
    assert!(!owner.security_allows_merge(&team_id(0), &publisher, &pr, &items).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert!(!owner.security_allows_merge(&team_id(0), &publisher, &pr, &items).await);
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        let mut check = item.security.clone().unwrap();
        check.state = SecurityState::Passed;
        item.set_security_check(check);
    }
    assert!(owner.security_allows_merge(&team_id(0), &publisher, &pr, &items).await);
}

/// An owner of the rig's own home, opened as the daemon opens it, so that the lead's worktree and the state are the run's.
async fn owner_of_the_rig(rig: &Rig) -> (Owner, mpsc::Receiver<crate::daemon::notifier::Delivery>) {
    let store = open_store(rig).await;
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let texts = Arc::new(HarnessPrompts::load(&prompts, language).await.unwrap());
    let engine = RunEngine::new(EngineParts {
        store: Arc::clone(&store),
        texts: Arc::clone(&texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: rig.history_test_clock(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(20),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: "/opt/bin".parse().unwrap(),
    });
    let (notices, deliveries) = mpsc::channel(64);
    let (events, _kept) = broadcast::channel(64);
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let parts = OwnerParts {
        state: store.load().await.unwrap(),
        team_texts: Arc::new(TeamPrompts::load(&prompts, language).await.unwrap()),
        question_texts: Arc::new(QuestionsPrompts::load(&prompts, language).await.unwrap()),
        rules: Arc::new(PromptLoader::load(&prompts, language).await.unwrap()),
        bus: AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            rig.home.absolute_root().clone(),
        ),
        opens: None,
        engine,
        clock: rig.history_test_clock(),
        rng: StdRng::seed_from_u64(88),
        notices,
        events,
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        tick: Duration::from_millis(25),
        store,
        notifier: agent_runtime::notify::Notifier::from_config(
            settings.config.notifications(),
            &rig.home,
            &settings.secrets,
        ),
        free_space: agent_runtime::disk::SharedFreeSpace::new(rig.free_space.clone()),
        settings,
        texts,
    };
    let owner = Owner::new(parts, CancellationToken::new()).with_pulls(pulls);
    (owner, deliveries)
}

/// An item approved by two reviewers in a real repository, whose team merges in autopilot with `[security] check = "always"`.
/// The security check has no free checker in this rig, so the item carries no verdict for its reviewed tip, and the look
/// that would merge it must leave it unmerged.
#[tokio::test]
async fn merge_approved_leaves_an_item_whose_security_check_runs_unmerged() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[security]\ncheck = \"always\"\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let (mut owner, mut deliveries) = owner_of_the_rig(&rig).await;
    owner.watch.polled.clear();
    owner.refresh_merge_queue();
    let pulls = owner.pulls.clone().unwrap();
    owner.merge_approved(&pulls, &team, &mut Look::default()).await.unwrap();
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    let item: ItemId = "1.1".parse().unwrap();
    assert!(matches!(
        owner.parts.state.team(&team).unwrap().item(item).unwrap().phase(),
        ItemPhase::Approved { .. }
    ));
}

/// The security checker's report of a rig item, after its run: the owner of the rig ends the check with `report`, as the
/// daemon does when the checker's run ends, and returns the comments of the item's pull request on the fake GitHub.
async fn security_comments_after(report: &str) -> Vec<String> {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[security]\ncheck = \"always\"\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let (mut owner, _deliveries) = owner_of_the_rig(&rig).await;
    let item: ItemId = "1.1".parse().unwrap();
    let checker = crate::fixtures::task(59);
    owner
        .parts
        .state
        .add_reviewer(
            &team,
            crate::fixtures::member(59, crate::fixtures::investigator("inv-sec"))
                .with_role(agent_core::kinds::Role::Security),
        )
        .unwrap();
    {
        let (_, mut task) = owner.parts.state.find_task_mut(&checker).unwrap();
        task.transition(agent_core::status::TaskStatus::Running).unwrap();
    }
    let tip: agent_core::state::CommitId = rig
        .remote_tip(&format!(
            "agents/claude-1/{}-1.1",
            owner.parts.state.team(&team).unwrap().crew().roster()[0].1.task()
        ))
        .parse()
        .unwrap();
    owner
        .parts
        .state
        .team_mut(&team)
        .unwrap()
        .item_mut(item)
        .unwrap()
        .set_security_check(agent_core::state::SecurityCheckState {
            tip,
            task: Some(checker.clone()),
            agent: Some("inv-sec".parse().unwrap()),
            state: SecurityState::Running,
            fix_passes: None,
        });
    let located = owner.locate(&checker).unwrap();
    owner.security_ended(&checker, &located, Some(report)).await.unwrap();
    rig.github.comments(1)
}

/// The comment of the security review among `comments`, which must be exactly one.
fn security_review(comments: &[String]) -> String {
    let found: Vec<&String> = comments
        .iter()
        .filter(|comment| comment.contains("Security review by"))
        .collect();
    let [one] = found.as_slice() else {
        panic!("one security review on the pull request, got {comments:#?}");
    };
    (*one).clone()
}

// A security verdict is posted on the pull request under a heading of its own, so that it is told apart from the
// reviews of the reviewers: the checker, the verdict and its report.
#[tokio::test]
async fn a_blocking_security_verdict_is_posted_as_a_security_review() {
    let comments = security_comments_after(
        "SECURITY VERDICT: BLOCK\n\nFINDING S1 [T2] crates/agent/src/x.rs:12\nthe token is logged\n\nSTATUS: DONE\n",
    )
    .await;

    let review = security_review(&comments);
    assert!(review.starts_with("### 🛡️ Security review by `inv-sec`"), "{review}");
    assert!(review.contains("SECURITY BLOCK"), "{review}");
    assert!(review.contains("FINDING S1 [T2] crates/agent/src/x.rs:12"), "{review}");
    assert!(review.contains("the token is logged"), "{review}");
    assert!(!review.contains("STATUS: DONE"), "{review}");
}

#[tokio::test]
async fn a_passing_security_verdict_is_posted_as_a_security_review() {
    let comments = security_comments_after("SECURITY VERDICT: PASS\nSCOPE: the whole diff\n\nSTATUS: DONE\n").await;

    let review = security_review(&comments);
    assert!(review.starts_with("### 🛡️ Security review by `inv-sec`"), "{review}");
    assert!(review.contains("SECURITY PASS"), "{review}");
    assert!(review.contains("SCOPE: the whole diff"), "{review}");
}
