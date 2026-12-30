//! Security launches use the reviewed tip and an investigator outside the review pass.

use std::sync::Arc;

use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::fixture::answers;
use crate::daemon::owner::rounds::{Look, rig};
use crate::fixtures::{at, task, team_id, team_state};
use agent_core::decide::wait::{Obligation, Waiting};
use agent_core::ids::RoundId;
use agent_core::kinds::Role;
use agent_core::protocol::{AnswerRequest, Client, Command};
use agent_core::state::{ItemPhase, PrNumber, PullRequest, SecurityState};
use agent_core::status::TaskStatus;
use agent_runtime::settings::Settings;

/// An approved item, a real scratch checkout and a local threat document.
fn approved(mode: &str) -> Daemon {
    let mut state = team_state();
    let id = "1.1".parse().unwrap();
    let branch: agent_core::ids::BranchName = "security-topic".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round("round-20261219-090000-test".parse().unwrap(), Some(id), at(0))
            .unwrap();
        team.advance_item(
            id,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: branch.clone(),
            },
        )
        .unwrap();
        team.advance_item(
            id,
            ItemPhase::InReview {
                pr: PullRequest {
                    number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
                    branch: branch.clone(),
                    opened_at: at(1),
                },
                reviews: vec![crate::fixtures::review("inv-codex", 4)],
            },
        )
        .unwrap();
        let reviews = {
            let mut item = team.item_mut(id).unwrap();
            item.submit_review(&task(4), agent_core::status::ReviewVerdict::Approve, at(2))
                .unwrap();
            let ItemPhase::InReview { reviews, .. } = item.phase() else {
                panic!("review phase")
            };
            reviews.clone()
        };
        team.advance_item(
            id,
            ItemPhase::Approved {
                pr: PullRequest {
                    number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
                    branch,
                    opened_at: at(1),
                },
                reviews,
            },
        )
        .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure(&format!("[security]\ncheck = \"{mode}\"\ndocument = \"threats.md\"\n"));
    std::fs::write(daemon.home.root().join("threats.md"), "Read every changed path.").unwrap();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "security-topic", None, "fixture\n");
    rig::git(&checkout, &["branch", "main"]);
    let head = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(
        &checkout,
        &["update-ref", "refs/team-agents/reviewed/security-topic", &head],
    );
    daemon
}

/// An item in review, a real scratch checkout and a local threat document.
fn in_review() -> Daemon {
    let mut state = team_state();
    let id = "1.1".parse().unwrap();
    let branch: agent_core::ids::BranchName = "security-topic".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round("round-20261219-090000-test".parse().unwrap(), Some(id), at(0))
            .unwrap();
        team.advance_item(
            id,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: branch.clone(),
            },
        )
        .unwrap();
        team.advance_item(
            id,
            ItemPhase::InReview {
                pr: PullRequest {
                    number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
                    branch,
                    opened_at: at(1),
                },
                reviews: vec![crate::fixtures::review("inv-codex", 4)],
            },
        )
        .unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure("[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n");
    std::fs::write(daemon.home.root().join("threats.md"), "Read every changed path.").unwrap();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "security-topic", None, "fixture\n");
    rig::git(&checkout, &["branch", "main"]);
    let head = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(
        &checkout,
        &["update-ref", "refs/team-agents/reviewed/security-topic", &head],
    );
    daemon
}

#[tokio::test]
async fn an_approved_item_starts_a_security_check_when_check_is_always() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref();
    assert_eq!(check.map(|check| &check.state), Some(&SecurityState::Running));
    let check = check.unwrap();
    assert_eq!(check.agent.as_ref().unwrap().as_str(), "inv-1");
    let (_, member) = team.find(check.task.as_ref().unwrap()).unwrap();
    assert_eq!(member.role(), Some(agent_core::kinds::Role::Security));
    assert_eq!(member.status(), agent_core::status::TaskStatus::Queued);
    let checkout = daemon.home.worktree_dir(team.repo(), check.task.as_ref().unwrap());
    assert_eq!(rig::git(&checkout, &["rev-parse", "HEAD"]), check.tip.as_str());
}

#[path = "scenarios.rs"]
mod scenarios;

#[path = "events.rs"]
pub(in crate::daemon::owner::rounds) mod events;

#[path = "request.rs"]
mod request;

/// Switches the configured investigator `name` from `claude` to `opencode`, a provider of its own, with the stand-in
/// binary the fixture uses for `opencode` runs.
fn on_opencode(daemon: &Daemon, name: &str) {
    let path = daemon.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let claude = format!("[investigators.{name}]\ncli = \"claude\"\n");
    assert!(config.contains(&claude), "{config}");
    let config = config.replace(&claude, &format!("[investigators.{name}]\ncli = \"opencode\"\n"));
    let stand_in = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team-cli.sh");
    let config = config.replace(
        "[binaries]\n",
        &format!("[binaries]\nopencode = \"{}\"\n", stand_in.display()),
    );
    std::fs::write(&path, config).unwrap();
}

/// Replaces the `[security]` block that [`approved`] appended, and drops its only investigator, so that no
/// investigator is free for a check.
fn without_investigators(daemon: &Daemon, security: &str) {
    let path = daemon.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let base = text
        .split("[security]")
        .next()
        .unwrap()
        .replace("[investigators.inv-1]\ncli = \"claude\"\n", "");
    std::fs::write(&path, format!("{base}{security}")).unwrap();
}

/// Commits `file` on the security branch of [`approved`] above `origin/main`, and reviews that new tip.
fn change_on_approved_branch(daemon: &Daemon, file: &str) {
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    let base = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(&checkout, &["update-ref", "refs/remotes/origin/main", &base]);
    let path = checkout.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "changed\n").unwrap();
    rig::git(&checkout, &["add", file]);
    rig::git(&checkout, &["commit", "-q", "-m", "Change a file"]);
    let tip = rig::git(&checkout, &["rev-parse", "HEAD"]);
    rig::git(
        &checkout,
        &["update-ref", "refs/team-agents/reviewed/security-topic", &tip],
    );
}

#[tokio::test]
async fn paths_mode_skips_a_diff_outside_the_paths_and_logs_it() {
    let daemon = approved("paths");
    change_on_approved_branch(&daemon, "docs/notes.md");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    let checkout = daemon.home.worktree_dir(team.repo(), &task(1));
    assert_eq!(check.state, SecurityState::Skipped);
    assert_eq!(check.tip.as_str(), rig::git(&checkout, &["rev-parse", "HEAD"]));
    assert_eq!(check.task, None);
}

#[tokio::test]
async fn paths_mode_checks_a_diff_touching_a_path() {
    let daemon = approved("paths");
    change_on_approved_branch(&daemon, "crates/agent-core/src/sandbox.rs");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    assert_eq!(check.state, SecurityState::Running);
    assert!(check.task.is_some());
}

#[tokio::test]
async fn no_free_checker_says_waits_for_a_free_security_checker() {
    let daemon = approved("always");
    without_investigators(&daemon, "[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_eq!(
        owner.round_obligation(team, round),
        Some(Obligation::FreeSecurityChecker)
    );
    assert_eq!(
        Waiting::For(Obligation::FreeSecurityChecker).text(),
        "a free security checker"
    );
}

#[tokio::test]
async fn a_running_check_says_waits_for_the_security_check() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_eq!(owner.round_obligation(team, round), Some(Obligation::Security));
    assert_eq!(Waiting::For(Obligation::Security).text(), "the security check");
}

/// Restores the investigator that [`without_investigators`] dropped, and gives `owner` the configuration of `daemon`.
async fn restore_investigator(daemon: &Daemon, owner: &mut Owner, security: &str) {
    let path = daemon.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let base = text.split("[security]").next().unwrap();
    std::fs::write(
        &path,
        format!("{base}[investigators.inv-1]\ncli = \"claude\"\n{security}"),
    )
    .unwrap();
    owner.parts.settings = Arc::new(Settings::load(&daemon.home).await.unwrap());
}

/// The round of the item 1.1 of the team of [`approved`].
fn round_of_the_item(owner: &Owner) -> RoundId {
    owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id()
        .clone()
}

#[tokio::test]
async fn a_started_check_replaces_the_free_checker_wait() {
    let security = "[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n";
    let daemon = approved("always");
    without_investigators(&daemon, security);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    {
        let team = owner.parts.state.team(&team_id(0)).unwrap();
        let round = team.round_of("1.1".parse().unwrap()).unwrap();
        assert_eq!(
            owner.round_obligation(team, round),
            Some(Obligation::FreeSecurityChecker)
        );
    }
    restore_investigator(&daemon, &mut owner, security).await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_eq!(owner.round_obligation(team, round), Some(Obligation::Security));
}

#[tokio::test]
async fn a_skipped_check_clears_a_stale_free_checker_wait() {
    let daemon = approved("paths");
    change_on_approved_branch(&daemon, "docs/notes.md");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let round = round_of_the_item(&owner);
    owner.watch.waits.insert(round, Obligation::FreeSecurityChecker);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_ne!(
        owner.round_obligation(team, round),
        Some(Obligation::FreeSecurityChecker)
    );
}

#[tokio::test]
async fn a_found_checker_without_a_document_clears_the_free_checker_wait() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let round = round_of_the_item(&owner);
    owner.watch.waits.insert(round, Obligation::FreeSecurityChecker);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let round = team.round_of("1.1".parse().unwrap()).unwrap();
    assert_ne!(
        owner.round_obligation(team, round),
        Some(Obligation::FreeSecurityChecker)
    );
    assert!(team.item("1.1".parse().unwrap()).unwrap().security.is_none());
}

#[tokio::test]
async fn a_round_waiting_for_a_free_security_checker_keeps_its_team_alive() {
    let daemon = approved("always");
    without_investigators(&daemon, "[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // The fixture's crew members are queued, and a queued member holds the team on its own: they wait instead, so
    // that only the security wait is left to hold the team.
    let queued: Vec<agent_core::ids::TaskId> = {
        let team = owner.parts.state.team(&team_id(0)).unwrap();
        team.crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers())
            .filter(|member| member.status() == TaskStatus::Queued)
            .map(|member| member.task().clone())
            .collect()
    };
    for task in queued {
        let (_, mut member) = owner.parts.state.find_task_mut(&task).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    // The first scan only records the team's idle watch; the second one, a day later, would remove the team.
    owner.check_idle_teams().await.unwrap();
    daemon.clock.advance(time::Duration::days(400));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
}

/// The report of a checker that passes the change.
const PASS_REPORT: &str = "SECURITY VERDICT: PASS\n";

/// The report of a checker that blocks the change at one finding.
const BLOCK_REPORT: &str =
    "SECURITY VERDICT: BLOCK\n\nFINDING S1 [T2] crates/agent/src/x.rs:12\nthe token is logged\n\nSTATUS: DONE\n";

/// An approved item whose security checker, `task(20)`, runs at the reviewed tip.
pub(super) async fn running_check() -> (Owner, crate::daemon::owner::fixture::Sinks, agent_core::state::CommitId) {
    let daemon = approved("always");
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    let tip: agent_core::state::CommitId = "0123456789012345678901234567890123456789".parse().unwrap();
    owner
        .parts
        .state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(20, crate::fixtures::investigator("inv-1")).with_role(Role::Security),
        )
        .unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
    }
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(agent_core::state::SecurityCheckState {
            tip: tip.clone(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Running,
            fix_passes: None,
        });
    (owner, sinks, tip)
}

/// The security check of the approved item `1.1`.
fn check_of(owner: &Owner) -> agent_core::state::SecurityCheckState {
    owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .security
        .clone()
        .unwrap()
}

#[tokio::test]
async fn a_pass_records_the_check_as_passed() {
    let (mut owner, _sinks, _tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(&task(20), &located, Some(PASS_REPORT))
        .await
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Passed);
}

#[tokio::test]
async fn a_block_records_the_check_as_blocked() {
    let (mut owner, _sinks, _tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Blocked);
}

#[tokio::test]
async fn an_ask_human_report_writes_the_question_and_asks_the_human() {
    let (mut owner, _sinks, _tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(
            &task(20),
            &located,
            Some("SECURITY VERDICT: ASK HUMAN\n\nFINDING S1 [T1] crates/agent/src/x.rs:3\nunclear\n"),
        )
        .await
        .unwrap();

    let SecurityState::AskingHuman { question } = check_of(&owner).state else {
        panic!("the check asks the human: {:?}", check_of(&owner).state)
    };
    assert!(owner.parts.store.home().questions_file(&task(20), question).exists());
}

/// The texts of the pull requests, without GitHub behind them: the tests of the verdict need the texts only.
async fn github_pulls(owner: &Owner) -> crate::daemon::owner::rounds::Pulls {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    crate::daemon::owner::rounds::Pulls {
        texts: Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        checks: Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        settings: agent_runtime::github::GitHubSettings::default(),
        token: agent_core::config::Secret::try_from("invented-test-token".to_owned()).unwrap(),
        trusted: vec![],
    }
}

/// The report of a checker that asks the human, with the one finding it names.
const ASK_REPORT: &str =
    "SECURITY VERDICT: ASK HUMAN\n\nFINDING S1 [T1] crates/agent/src/x.rs:3\nunclear\n\nSTATUS: DONE\n";

/// The question number the checker of the approved item asks the human with.
fn asked_question(owner: &Owner) -> std::num::NonZeroU32 {
    match check_of(owner).state {
        SecurityState::AskingHuman { question } => question,
        other => panic!("the check asks the human: {other:?}"),
    }
}

/// The questions file of the checker `task(20)` with the human's `answer` to its question.
fn answered(answer: &str) -> agent_core::questions::QuestionsFile {
    let text = format!(
        "# Questions — {}\n\n## 1. Merge the pull request?\na) allow — merge it\nb) refuse — send it back\n\n**Recommended:** b) — refuse\n\n**Verdict:** {answer}\n",
        task(20)
    );
    agent_core::questions::QuestionsFile::parse(&text).unwrap()
}

#[tokio::test]
async fn ask_human_writes_the_question_and_holds_the_merge() {
    let (mut owner, _sinks, tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(ASK_REPORT))
        .await
        .unwrap();

    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
    let question = asked_question(&owner);
    assert!(owner.parts.store.home().questions_file(&task(20), question).exists());
}

#[tokio::test]
async fn allow_merges() {
    let (mut owner, _sinks, tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(ASK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);

    owner
        .after_answer_with_cause(&task(20), &located, question, &answered("a"))
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Allowed);
    assert!(owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn any_other_answer_refuses() {
    let (mut owner, _sinks, tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(ASK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);

    owner
        .after_answer_with_cause(&task(20), &located, question, &answered("b"))
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Refused);
    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn a_missing_document_tells_the_human_once() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    let (sender, mut notices) = tokio::sync::mpsc::channel(4);
    owner.parts.notices = sender;

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    notices
        .try_recv()
        .expect("the human is told that the document is missing");
    assert!(notices.try_recv().is_err(), "the human is told once");
    assert!(
        matches!(
            check_of_or_none(&owner).map(|check| check.state),
            Some(SecurityState::AskingHuman { .. })
        ),
        "the question about the missing document holds the check: no checker run is started"
    );
}

#[tokio::test]
async fn a_missing_document_asks_the_human() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let check = check_of(&owner);
    let task = check.task.clone().expect("the checker has a task");
    let question = asked_question(&owner);
    let located = owner.locate(&task).unwrap();
    let path = owner.parts.store.home().questions_file(&task, question);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("threats.md"), "the question names the document: {text}");
    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &check.tip));

    owner
        .after_answer_with_cause(&task, &located, question, &answered("a"))
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Allowed);
    assert!(owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &check.tip));
}

/// The security check of the approved item `1.1`, if it has one.
fn check_of_or_none(owner: &Owner) -> Option<agent_core::state::SecurityCheckState> {
    owner
        .parts
        .state
        .team(&team_id(0))?
        .item("1.1".parse().ok()?)?
        .security
        .clone()
}

#[tokio::test]
async fn the_merge_waits_while_the_check_runs() {
    let (owner, _sinks, tip) = running_check().await;

    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn a_pass_merges_the_pull_request() {
    let (mut owner, _sinks, tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(PASS_REPORT))
        .await
        .unwrap();

    assert!(owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn check_off_merges_as_before() {
    let daemon = approved("off");
    let (owner, _sinks) = daemon.bare_owner().await;
    let tip: agent_core::state::CommitId = "0123456789012345678901234567890123456789".parse().unwrap();

    assert!(owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn a_missing_document_question_is_answerable() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let task = check_of(&owner).task.clone().expect("the checker has a task");
    let question = asked_question(&owner);
    let status = owner.parts.state.find_task(&task).unwrap().member.status();
    assert_eq!(status, TaskStatus::Questions);

    let request = AnswerRequest {
        task,
        number: question,
        answers: answers(&[(1, "a")]),
    };
    let reply = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    let Ok(_) = reply else {
        panic!("the human's answer is refused: {reply:?}");
    };
    assert_eq!(check_of(&owner).state, SecurityState::Allowed);
}

/// Starts the numbered findings of the approved item `1.1`, as a pull request does when it is opened.
fn start_ledger(owner: &mut Owner) {
    let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
    team.item_mut("1.1".parse().unwrap()).unwrap().start_findings();
}

/// The approved item `1.1` of the fixture.
fn item_1_1(owner: &Owner) -> &agent_core::state::ItemProgress {
    owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
}

#[tokio::test]
async fn a_block_starts_a_fix_pass_with_the_findings() {
    let (mut owner, _sinks, _tip) = running_check().await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();

    let item = item_1_1(&owner);
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
    let [pass] = item.fix_passes() else {
        panic!("one fix pass, got {:?}", item.fix_passes());
    };
    let [review] = pass.requested_by.as_slice() else {
        panic!("one review of the checker, got {:?}", pass.requested_by);
    };
    assert_eq!(review.task, task(20));
    assert!(matches!(
        review.outcome,
        agent_core::state::ReviewOutcome::Submitted {
            verdict: agent_core::status::ReviewVerdict::RequestChanges,
            ..
        }
    ));
    let [recorded] = item.findings().unwrap().entries() else {
        panic!("one finding, got {:?}", item.findings().unwrap().entries());
    };
    assert_eq!(recorded.finding.place, "crates/agent/src/x.rs:12");
}

/// Like [`running_check`], with the configuration's `[review]` section `review` written after the security section.
async fn running_check_with(
    review: &str,
) -> (Owner, crate::daemon::owner::fixture::Sinks, agent_core::state::CommitId) {
    let daemon = approved("always");
    daemon.configure(review);
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    let tip: agent_core::state::CommitId = "0123456789012345678901234567890123456789".parse().unwrap();
    owner
        .parts
        .state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(20, crate::fixtures::investigator("inv-1")).with_role(Role::Security),
        )
        .unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
    }
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(agent_core::state::SecurityCheckState {
            tip: tip.clone(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Running,
            fix_passes: None,
        });
    (owner, sinks, tip)
}

#[tokio::test]
async fn a_block_at_the_fix_pass_limit_asks_the_human_as_today() {
    let (mut owner, _sinks, _tip) = running_check_with("[review]\nfix_passes = 0").await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();

    let item = item_1_1(&owner);
    assert!(matches!(item.phase(), ItemPhase::Approved { .. }), "{:?}", item.phase());
    assert!(item.fix_passes().is_empty(), "{:?}", item.fix_passes());
    assert!(
        matches!(check_of(&owner).state, SecurityState::AskingHuman { .. }),
        "{:?}",
        check_of(&owner).state
    );
    assert_eq!(Owner::security_check_obligation(item), Some(Obligation::Human));
}

#[tokio::test]
async fn any_other_answer_refuses_and_starts_a_fix_pass() {
    let (mut owner, _sinks, _tip) = running_check().await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(ASK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);

    let request = AnswerRequest {
        task: task(20),
        number: question,
        answers: answers(&[(1, "b")]),
    };
    let reply = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    let Ok(_) = reply else {
        panic!("the human's answer is refused: {reply:?}");
    };

    assert_eq!(check_of(&owner).state, SecurityState::Refused);
    let item = item_1_1(&owner);
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
    let [pass] = item.fix_passes() else {
        panic!("one fix pass, got {:?}", item.fix_passes());
    };
    assert_eq!(
        pass.requested_by
            .iter()
            .map(|review| review.task.clone())
            .collect::<Vec<_>>(),
        vec![task(20)]
    );
    let [recorded] = item.findings().unwrap().entries() else {
        panic!("one finding, got {:?}", item.findings().unwrap().entries());
    };
    assert_eq!(recorded.finding.place, "crates/agent/src/x.rs:3");
}

#[tokio::test]
async fn an_unreadable_report_gets_one_correction_then_asks_the_human() {
    let (mut owner, _sinks, _tip) = running_check().await;
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Waiting).unwrap();
    }
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(&task(20), &located, Some("a report without a verdict"))
        .await
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Running);
    let status = owner.parts.state.find_task(&task(20)).unwrap().member.status();
    assert_eq!(status, TaskStatus::Queued, "the checker is asked to correct its report");

    owner
        .security_ended(&task(20), &located, Some("a second report without a verdict"))
        .await
        .unwrap();

    assert!(
        matches!(check_of(&owner).state, SecurityState::AskingHuman { .. }),
        "{:?}",
        check_of(&owner).state
    );
}

#[tokio::test]
async fn a_failed_checker_is_replaced_by_another_agent() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.transition(TaskStatus::Failed).unwrap();
    }

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked");
    assert_eq!(second.state, SecurityState::Running);
    assert_ne!(second.task, Some(first_task), "the failed checker is replaced");
    assert_ne!(second.agent, first.agent, "the replacement is another agent");
}
#[tokio::test]
async fn a_release_commit_keeps_the_pass() {
    let daemon = approved("always");
    change_on_approved_branch(&daemon, "src/lib.rs");
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    let reviewed: agent_core::state::CommitId = rig::git(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .set_security_check(agent_core::state::SecurityCheckState {
            tip: reviewed.clone(),
            task: None,
            agent: None,
            state: SecurityState::Passed,
            fix_passes: None,
        });

    // The harness's release commit goes on the branch after the reviewed tip: the reviewed ref does not move, so the pass holds.
    std::fs::write(checkout.join("RELEASE"), "release\n").unwrap();
    rig::git(&checkout, &["add", "RELEASE"]);
    rig::git(&checkout, &["commit", "-q", "-m", "Release agent-core"]);

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Passed);
    assert_eq!(check_of(&owner).tip, reviewed);
    assert_eq!(check_of(&owner).task, None, "no new checker is started");
}

#[tokio::test]
async fn a_new_tip_after_a_fix_pass_gets_a_new_check() {
    let daemon = approved("always");
    change_on_approved_branch(&daemon, "src/lib.rs");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let old_tip: agent_core::state::CommitId = "0123456789012345678901234567890123456789".parse().unwrap();
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        item.set_security_check(agent_core::state::SecurityCheckState {
            tip: old_tip.clone(),
            task: None,
            agent: None,
            state: SecurityState::Passed,
            fix_passes: None,
        });
    }

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    let new_tip: agent_core::state::CommitId = rig::git(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    assert_ne!(new_tip, old_tip);
    assert_eq!(check_of(&owner).tip, new_tip, "the check is for the new reviewed tip");
    assert_eq!(check_of(&owner).state, SecurityState::Running);
    assert!(check_of(&owner).task.is_some(), "a new checker is started");
}

#[tokio::test]
async fn a_block_at_the_fix_pass_limit_asks_the_human_and_allow_merges() {
    let (mut owner, _sinks, tip) = running_check_with("[review]\nfix_passes = 0").await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);

    owner
        .after_answer_with_cause(&task(20), &located, question, &answered("a"))
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Allowed);
    assert!(owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn a_block_at_the_fix_pass_limit_holds_when_the_human_refuses() {
    let (mut owner, _sinks, tip) = running_check_with("[review]\nfix_passes = 0").await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);

    owner
        .after_answer_with_cause(&task(20), &located, question, &answered("b"))
        .unwrap();

    assert_eq!(check_of(&owner).state, SecurityState::Refused);
    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &tip));
}

#[tokio::test]
async fn a_correction_budget_is_renewed_by_a_verdict() {
    let (mut owner, _sinks, _tip) = running_check().await;
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Waiting).unwrap();
    }
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some("a report without a verdict"))
        .await
        .unwrap();
    owner
        .security_ended(&task(20), &located, Some(PASS_REPORT))
        .await
        .unwrap();
    assert_eq!(check_of(&owner).state, SecurityState::Passed);

    // The same checker runs the check of a new tip: its first unreadable report gets a correction again.
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        let mut check = item.security.clone().unwrap();
        check.state = SecurityState::Running;
        item.set_security_check(check);
    }
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.transition(TaskStatus::Waiting).unwrap();
    }
    owner
        .security_ended(&task(20), &located, Some("a new report without a verdict"))
        .await
        .unwrap();

    assert_eq!(
        check_of(&owner).state,
        SecurityState::Running,
        "a correction, not a question"
    );
    let status = owner.parts.state.find_task(&task(20)).unwrap().member.status();
    assert_eq!(status, TaskStatus::Queued, "the checker is asked to correct its report");
}

#[tokio::test]
async fn a_failed_report_write_leaves_no_security_check() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    std::fs::write(daemon.home.root().join("records"), "not a directory").unwrap();

    let result = owner.ask_security_checks(&team_id(0), &mut Look::default()).await;

    let Err(crate::daemon::owner::rounds::PublishError::Store(error)) = result else {
        panic!("the report write fails: {result:?}");
    };
    assert!(
        matches!(error, agent_runtime::store::StoreError::CreateDir { .. }),
        "the report write failed with {error:?}"
    );
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    assert!(
        team.item("1.1".parse().unwrap()).unwrap().security.is_none(),
        "the failed report write leaves no security check"
    );
    assert!(
        !team
            .reviewers()
            .iter()
            .any(|member| member.role() == Some(Role::Security)),
        "the failed report write adds no security checker"
    );
}

#[tokio::test]
async fn a_failed_missing_document_outcome_rolls_back_the_security_state() {
    let daemon = in_review();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    let team = team_id(0);
    let id: agent_core::ids::ItemId = "1.1".parse().unwrap();
    let ItemPhase::InReview { pr, .. } = item_1_1(&owner).phase() else {
        panic!("the item is in review");
    };
    let pr = pr.clone();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    let tip: agent_core::state::CommitId = rig::git(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    let lead = owner.lead_of(&team).unwrap();
    let git = owner.worktree_git(&lead.repo, &lead.task, &lead.agent).unwrap();
    let checker = crate::daemon::review::Reviewer {
        name: "inv-1".parse().unwrap(),
        slot: crate::daemon::review::Slot::New,
    };
    let source = daemon.home.root().join("threats.md");
    let unreadable = super::Unreadable {
        team: &team,
        id,
        pr: &pr,
        path: &source,
        tip: &tip,
        reason: "the file does not exist".to_owned(),
    };

    let result = owner
        .ask_unreadable_document(&git, &lead, checker, &unreadable, at(0))
        .await;

    let Err(crate::daemon::owner::rounds::PublishError::Owner(error)) = result else {
        panic!("the logged outcome fails for the item in review: {result:?}");
    };
    assert!(
        matches!(error.as_ref(), crate::daemon::owner::OwnerError::LostItem { .. }),
        "the logged outcome fails with the lost item: {error:?}"
    );
    assert!(
        item_1_1(&owner).security.is_none(),
        "the failed outcome leaves no security check"
    );
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    assert!(
        !team
            .reviewers()
            .iter()
            .any(|member| member.role() == Some(Role::Security)),
        "the failed outcome adds no security checker"
    );
}

#[tokio::test]
async fn a_refused_missing_document_question_keeps_the_diagnostic() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    start_ledger(&mut owner);
    let task = check_of(&owner).task.clone().expect("the checker has a task");
    let question = asked_question(&owner);

    let request = AnswerRequest {
        task,
        number: question,
        answers: answers(&[(1, "b")]),
    };
    let reply = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    let Ok(_) = reply else {
        panic!("the human's answer is refused: {reply:?}");
    };

    let item = item_1_1(&owner);
    let [recorded] = item.findings().unwrap().entries() else {
        panic!("one finding, got {:?}", item.findings().unwrap().entries());
    };
    assert!(
        recorded.finding.text.contains("cannot be read at"),
        "the finding keeps the diagnostic: {}",
        recorded.finding.text
    );
    assert!(
        recorded.finding.text.contains("threats.md"),
        "the finding names the document: {}",
        recorded.finding.text
    );
}

#[tokio::test]
async fn a_failed_agent_is_not_chosen_again_while_another_is_free() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n");
    let (owner, _sinks) = daemon.bare_owner().await;
    let config = &owner.parts.settings.config;
    let state = &owner.parts.state;
    let item: agent_core::ids::ItemId = "1.1".parse().unwrap();
    let first = crate::daemon::review::security_checker(
        state,
        config,
        &team_id(0),
        item,
        at(0),
        &std::collections::BTreeSet::new(),
    )
    .expect("a free checker");
    let failed: std::collections::BTreeSet<agent_core::ids::AgentName> =
        std::collections::BTreeSet::from([first.name.as_str().parse().unwrap()]);

    let second = crate::daemon::review::security_checker(state, config, &team_id(0), item, at(0), &failed)
        .expect("another free checker");

    assert_ne!(
        second.name.as_str(),
        first.name.as_str(),
        "the agent that already failed is not chosen again"
    );
}

/// Moves the fixing item `1.1` back to approved with two approving reviews, keeping its fix passes.
fn reapprove_after_fix(owner: &mut Owner) {
    use agent_core::state::{Review, ReviewOutcome};
    use agent_core::status::ReviewVerdict;
    let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
    let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
    let ItemPhase::Fixing { pr, .. } = item.phase().clone() else {
        panic!("the item is fixing");
    };
    let review = |reviewer: &str, number: u32| Review {
        reviewer: reviewer.parse().unwrap(),
        task: task(number),
        requested_at: at(1),
        outcome: ReviewOutcome::Submitted {
            verdict: ReviewVerdict::Approve,
            at: at(2),
        },
    };
    let reviews = vec![review("inv-a", 40), review("inv-b", 41)];
    item.advance(ItemPhase::InReview {
        pr: pr.clone(),
        reviews: reviews.clone(),
    })
    .unwrap();
    item.advance(ItemPhase::Approved { pr, reviews }).unwrap();
}

/// Renders the prompt the fixer of item `1.1` gets for its current fix pass.
async fn fix_pass_prompt(owner: &Owner) -> String {
    use crate::daemon::owner::rounds::prompts::{Addition, sections_for};
    use crate::daemon::owner::start::Context;
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let assignee = match team.item("1.1".parse().unwrap()).unwrap().phase() {
        ItemPhase::Fixing { assignee, .. } => assignee.clone(),
        other => panic!("the item is not fixing: {other:?}"),
    };
    let task_id = team
        .crew()
        .roster()
        .into_iter()
        .find(|(_, member)| member.agent().name() == assignee.as_str())
        .map(|(_, member)| member.task().clone())
        .expect("a crew member fixes the item");
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        owner.parts.settings.config.language(),
    )
    .await
    .unwrap();
    let ctx = Context {
        state: &owner.parts.state,
        settings: &owner.parts.settings,
        texts: &owner.parts.texts,
        team_texts: &owner.parts.team_texts,
        question_texts: &owner.parts.question_texts,
        rules: &owner.parts.rules,
        home: owner.parts.store.home(),
        clock: &owner.parts.clock,
        why: None,
        autopilot: Some(&texts),
        checks: None,
    };
    let found = owner.parts.state.find_task(&task_id).unwrap();
    let working = owner.parts.store.home().root().to_path_buf();
    match sections_for(&ctx, &texts, &found, &working, None).await.unwrap() {
        Some(Addition::Append(text) | Addition::Replace(text)) => text,
        None => panic!("the fixer gets a fix-pass prompt"),
    }
}

#[tokio::test]
async fn a_refused_checker_is_replaced_by_another_agent() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n[replacement]\nlimit_retries = 0\n");
    on_opencode(&daemon, "inv-2");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.begin_run(crate::fixtures::run(20), at(0), None).unwrap();
        checker
            .end_run(at(1), agent_core::state::RunEnd::QuotaExhausted { resets_at: None })
            .unwrap();
        checker.transition(TaskStatus::Paused).unwrap();
    }
    owner.parts.state.record_limit_refusals(first_task.clone(), 1);

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked");
    assert_eq!(second.state, SecurityState::Running);
    assert_ne!(second.task, Some(first_task), "the refused checker is replaced");
    assert_eq!(
        second.agent.as_ref().map(agent_core::ids::AgentName::as_str),
        Some("inv-2"),
        "the replacement is another agent"
    );
}

#[tokio::test]
async fn a_checker_of_a_held_account_is_replaced_by_another_agent() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n");
    on_opencode(&daemon, "inv-2");
    let path = daemon.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let config = config.replace(
        "[investigators.inv-1]\ncli = \"claude\"\n",
        "[investigators.inv-1]\ncli = \"claude\"\naccount = \"inv-account\"\n",
    );
    std::fs::write(
        &path,
        format!("{config}\n[accounts.inv-account]\nowner = \"inv\"\nhold_at = 0.5\n"),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.transition(TaskStatus::Paused).unwrap();
    }
    let now = agent_core::state::Timestamp::now(&owner.parts.clock).unwrap();
    let until = agent_core::state::Timestamp::from_utc(now.as_utc() + time::Duration::days(5)).unwrap();
    owner
        .parts
        .state
        .record_account_hold("inv-account".parse().unwrap(), Some(until));

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked");
    assert_eq!(second.state, SecurityState::Running);
    assert_ne!(second.task, Some(first_task), "the held checker is replaced");
    assert_eq!(
        second.agent.as_ref().map(agent_core::ids::AgentName::as_str),
        Some("inv-2"),
        "the replacement is another agent"
    );
}

#[tokio::test]
async fn a_paused_checker_is_replaced_only_after_the_patience() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n");
    on_opencode(&daemon, "inv-2");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.begin_run(crate::fixtures::run(20), at(0), None).unwrap();
        checker.end_run(at(1), agent_core::state::RunEnd::Stopped).unwrap();
        checker.transition(TaskStatus::Paused).unwrap();
    }

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert_eq!(
        check_of(&owner).task,
        Some(first_task.clone()),
        "a paused checker is kept until the patience is over"
    );

    daemon.clock.advance(time::Duration::minutes(16));
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked");
    assert_ne!(
        second.task,
        Some(first_task),
        "the paused checker is replaced after the patience"
    );
    assert_eq!(
        second.agent.as_ref().map(agent_core::ids::AgentName::as_str),
        Some("inv-2"),
        "the replacement is another agent"
    );
}

#[tokio::test]
async fn a_refused_checker_is_not_replaced_by_its_provider() {
    let daemon = approved("always");
    daemon.configure(
        "[investigators.inv-2]\ncli = \"claude\"\n[investigators.inv-3]\ncli = \"claude\"\n[replacement]\nlimit_retries = 0\n",
    );
    on_opencode(&daemon, "inv-3");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.begin_run(crate::fixtures::run(20), at(0), None).unwrap();
        checker
            .end_run(at(1), agent_core::state::RunEnd::QuotaExhausted { resets_at: None })
            .unwrap();
        checker.transition(TaskStatus::Paused).unwrap();
    }
    owner.parts.state.record_limit_refusals(first_task.clone(), 1);

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked");
    assert_ne!(second.task, Some(first_task), "the refused checker is replaced");
    assert_eq!(
        second.agent.as_ref().map(agent_core::ids::AgentName::as_str),
        Some("inv-3"),
        "the provider that refused the checker is not chosen"
    );
}

#[tokio::test]
async fn a_replaced_checker_task_is_stopped_and_released() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n[replacement]\nlimit_retries = 0\n");
    on_opencode(&daemon, "inv-2");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.begin_run(crate::fixtures::run(20), at(0), None).unwrap();
        checker
            .end_run(at(1), agent_core::state::RunEnd::QuotaExhausted { resets_at: None })
            .unwrap();
        checker.transition(TaskStatus::Paused).unwrap();
    }
    owner.parts.state.record_limit_refusals(first_task.clone(), 1);
    owner.parts.state.hold_task_for_account(first_task.clone());

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_ne!(second.task, Some(first_task.clone()), "the refused checker is replaced");
    let old = owner.parts.state.find_task(&first_task).unwrap();
    assert_eq!(
        old.member.status(),
        TaskStatus::Stopped,
        "the replaced checker is stopped"
    );
    assert!(
        !owner
            .parts
            .state
            .tasks_held_by_account()
            .any(|held| held == &first_task),
        "the replaced checker is released from its account"
    );
}

#[tokio::test]
async fn a_replaced_checker_task_is_stopped_and_released_when_the_document_is_missing() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n[replacement]\nlimit_retries = 0\n");
    on_opencode(&daemon, "inv-2");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
        checker.begin_run(crate::fixtures::run(20), at(0), None).unwrap();
        checker
            .end_run(at(1), agent_core::state::RunEnd::QuotaExhausted { resets_at: None })
            .unwrap();
        checker.transition(TaskStatus::Paused).unwrap();
    }
    owner.parts.state.record_limit_refusals(first_task.clone(), 1);
    owner.parts.state.hold_task_for_account(first_task.clone());
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked");
    assert_ne!(second.task, Some(first_task.clone()), "the refused checker is replaced");
    assert!(
        matches!(second.state, SecurityState::AskingHuman { .. }),
        "the missing document asks the human: {:?}",
        second.state
    );
    let old = owner.parts.state.find_task(&first_task).unwrap();
    assert_eq!(
        old.member.status(),
        TaskStatus::Stopped,
        "the replaced checker is stopped"
    );
    assert!(
        !owner
            .parts
            .state
            .tasks_held_by_account()
            .any(|held| held == &first_task),
        "the replaced checker is released from its account"
    );
}

/// Makes the findings ledger of item `1.1` one of the rotating verification protocol.
fn start_verifying_ledger(owner: &mut Owner) {
    start_ledger(owner);
    let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
    let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
    *item.findings_mut().unwrap() = agent_core::state::Findings::verifying(agent_core::config::ReviewCount::TWO);
}

#[tokio::test]
async fn a_refusal_at_the_fix_pass_limit_renews_the_budget_and_starts_a_fix_pass() {
    let (mut owner, _sinks, _tip) = running_check_with("[review]\nfix_passes = 1").await;
    start_verifying_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();
    assert!(matches!(item_1_1(&owner).phase(), ItemPhase::Fixing { .. }));
    reapprove_after_fix(&mut owner);
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        let mut check = item.security.clone().unwrap();
        check.state = SecurityState::Running;
        item.set_security_check(check);
    }
    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);

    let request = AnswerRequest {
        task: task(20),
        number: question,
        answers: answers(&[(1, "b")]),
    };
    let reply = owner
        .answer_request(&Client::Cli, request, agent_core::decide::control::DecidedBy::Human)
        .await
        .unwrap();
    let Ok(_) = reply else {
        panic!("the human's answer is refused: {reply:?}");
    };

    let item = item_1_1(&owner);
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
    assert_eq!(item.fix_passes().len(), 2, "the refusal starts a renewed fix pass");
    assert_eq!(
        item.findings()
            .unwrap()
            .verification()
            .map(|context| context.extra_fix_passes),
        Some(1),
        "the refusal grants the configured fix passes again"
    );
}

#[tokio::test]
async fn a_new_check_resets_the_correction_budget_of_a_reused_checker() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let checker = check_of(&owner).task.clone().unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&checker).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let located = owner.locate(&checker).unwrap();
    owner
        .security_ended(&checker, &located, Some("a report without a verdict"))
        .await
        .unwrap();
    owner
        .security_ended(&checker, &located, Some("another report without a verdict"))
        .await
        .unwrap();
    let question = asked_question(&owner);
    owner
        .after_answer_with_cause(&checker, &located, question, &answered("a"))
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&checker).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    change_on_approved_branch(&daemon, "src/lib.rs");
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert_eq!(check_of(&owner).task.as_ref(), Some(&checker), "the checker is reused");
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&checker).unwrap();
        if member.status() == TaskStatus::Queued {
            member.transition(TaskStatus::Running).unwrap();
        }
        member.transition(TaskStatus::Waiting).unwrap();
    }
    owner
        .security_ended(&checker, &located, Some("a new report without a verdict"))
        .await
        .unwrap();

    assert_eq!(
        check_of(&owner).state,
        SecurityState::Running,
        "a correction, not a question"
    );
    let status = owner.parts.state.find_task(&checker).unwrap().member.status();
    assert_eq!(status, TaskStatus::Queued, "the checker is asked to correct its report");
}

#[tokio::test]
async fn a_second_fix_pass_prompt_names_the_finding_and_keeps_its_report() {
    let (mut owner, _sinks, _tip) = running_check().await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();
    reapprove_after_fix(&mut owner);
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        let mut check = item.security.clone().unwrap();
        check.state = SecurityState::Running;
        item.set_security_check(check);
    }
    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();

    let prompt = fix_pass_prompt(&owner).await;

    assert!(prompt.contains("crates/agent/src/x.rs:12"), "{prompt}");
    assert!(prompt.contains("the token is logged"), "{prompt}");
    assert!(prompt.contains("### Review by inv-1"), "{prompt}");
}

#[tokio::test]
async fn a_fix_pass_look_tells_the_item_is_back_at_work() {
    let (owner, _sinks, _tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();

    let look = owner.fixing_look(&located, "1.1".parse().unwrap()).unwrap();

    assert!(look.changed);
    let [event] = look.events.as_slice() else {
        panic!("one event for the item's status");
    };
    let agent_core::protocol::EventKind::ItemStatus { status, .. } = event else {
        panic!("the event is the item's status");
    };
    assert_eq!(*status, agent_core::status::ItemStatus::InProgress);
}

#[tokio::test]
async fn a_supervisor_cannot_answer_a_security_question() {
    use agent_core::decide::control::{DecidedBy, Refusal};
    use agent_core::protocol::FailureKind;

    let (mut owner, _sinks, _tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(ASK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);
    let path = owner.parts.store.home().questions_file(&task(20), question);
    let before = std::fs::read(&path).unwrap();
    let state_before = owner.parts.state.clone();
    let Command::Answer(request) = crate::daemon::owner::fixture::answer(20, question.get(), &[(1, "a")]) else {
        panic!("the fixture builds an answer command");
    };
    let decider = DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    };

    let reply = owner
        .answer_request(&Client::Cli, request, decider.clone())
        .await
        .unwrap();

    let Err(failure) = reply else {
        panic!("a supervisor's answer to a security question is refused");
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(
        matches!(
            owner.security_refusal(&located, &task(20), question, &decider),
            Some(Refusal::HumanOnly { .. })
        ),
        "the refusal of a supervisor's security answer is Refusal::HumanOnly"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "the questions file is unchanged");
    assert_eq!(owner.parts.state, state_before, "the whole state is unchanged");
    assert!(matches!(check_of(&owner).state, SecurityState::AskingHuman { .. }));
}

#[tokio::test]
async fn the_humans_answer_to_a_security_question_is_applied() {
    use agent_core::decide::control::DecidedBy;

    let (mut owner, _sinks, _tip) = running_check().await;
    let located = owner.locate(&task(20)).unwrap();
    owner
        .security_ended(&task(20), &located, Some(ASK_REPORT))
        .await
        .unwrap();
    let question = asked_question(&owner);
    let Command::Answer(request) = crate::daemon::owner::fixture::answer(20, question.get(), &[(1, "a")]) else {
        panic!("the fixture builds an answer command");
    };

    let reply = owner
        .answer_request(&Client::Cli, request, DecidedBy::Human)
        .await
        .unwrap();

    assert!(
        matches!(reply, Ok((agent_core::protocol::Reply::Applied { .. }, _))),
        "the human's answer is applied: {reply:?}"
    );
}

// A blocking finding of the security check is named as one wherever the findings are listed (the pull request's list,
// the fix-pass prompt): its rule is `security` and the threat.
#[tokio::test]
async fn a_security_finding_is_marked_as_one_in_the_findings() {
    let (mut owner, _sinks, _tip) = running_check().await;
    start_ledger(&mut owner);
    let located = owner.locate(&task(20)).unwrap();

    owner
        .security_ended(&task(20), &located, Some(BLOCK_REPORT))
        .await
        .unwrap();

    let [recorded] = item_1_1(&owner).findings().unwrap().entries() else {
        panic!("one finding, got {:?}", item_1_1(&owner).findings().unwrap().entries());
    };
    assert_eq!(recorded.finding.rule, "security T2");
}

#[tokio::test]
async fn a_security_only_investigator_is_a_security_checker_but_never_a_reviewer() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-guard]\ncli = \"claude\"\nsecurity_only = true\n");
    let (owner, _sinks) = daemon.bare_owner().await;
    let config = &owner.parts.settings.config;
    let state = &owner.parts.state;

    let reviewers: Vec<String> = crate::daemon::review::free_reviewers(state, config, &team_id(0))
        .into_iter()
        .map(|reviewer| reviewer.name.to_string())
        .collect();
    assert_eq!(reviewers, ["inv-1"], "only the general investigator reviews");

    let failed: std::collections::BTreeSet<agent_core::ids::AgentName> =
        std::collections::BTreeSet::from(["inv-1".parse().unwrap()]);
    let checker =
        crate::daemon::review::security_checker(state, config, &team_id(0), "1.1".parse().unwrap(), at(0), &failed)
            .expect("the security-only investigator checks");
    assert_eq!(checker.name.as_str(), "inv-guard");
}

// An item fixed in its description alone keeps the reviewed tip it was checked at: the block it got is still a block, so
// the daemon checks it again with another checker.
#[tokio::test]
async fn a_rig_item_fixed_in_its_description_only_starts_a_second_check() {
    let daemon = approved("always");
    // A second investigator: the first checker is done with its task, and a done security task serves no other check.
    daemon.configure("[investigators.inv-2]\ncli = \"claude\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = Some(github_pulls(&owner).await);

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let first = check_of(&owner);
    let first_task = first.task.clone().unwrap();
    {
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
    }
    start_ledger(&mut owner);
    let located = owner.locate(&first_task).unwrap();
    owner
        .security_ended(&first_task, &located, Some(BLOCK_REPORT))
        .await
        .unwrap();
    {
        // The checker is done with its task: it is free, and no CLI runs for it.
        let (_, mut checker) = owner.parts.state.find_task_mut(&first_task).unwrap();
        checker.transition(TaskStatus::Done).unwrap();
    }

    let item = item_1_1(&owner);
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
    assert_eq!(item.fix_passes().len(), 1, "the block starts one fix pass");
    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &first.tip));

    // The item is fixed in its description alone: no commit is made and the reviewed ref does not move.
    reapprove_after_fix(&mut owner);

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let second = check_of(&owner);
    assert_eq!(second.tip, first.tip, "the same reviewed tip is checked again");
    assert_eq!(second.state, SecurityState::Running, "a second check starts");
    let second_task = second.task.clone().unwrap();
    assert_ne!(second_task, first_task, "the second check has another checker");
    let item = item_1_1(&owner);
    assert_eq!(item.fix_passes().len(), 1, "the second check starts no fix pass");
    assert!(!owner.security_merge_ready(&team_id(0), &["1.1".parse().unwrap()], &second.tip));

    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();

    let third = check_of(&owner);
    assert_eq!(third.task, Some(second_task), "no third check is launched");
    assert_eq!(third.state, SecurityState::Running, "the second check still runs");
    assert_eq!(third.tip, first.tip, "the reviewed tip does not move");
}
