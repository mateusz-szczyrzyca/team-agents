//! `[repo.stages] after_pr_published` checks run on every tip pushed to a pull request, the merge waits for them at
//! the approved tip, and a failed check sends the approved round to a fix pass with its output.

use std::num::NonZeroU32;

use agent_core::config::StageName;
use agent_core::ids::TaskId;
use agent_core::ids::TeamId;
use agent_core::state::{ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};

use super::rig::{ONE, Rig, investigator, normal};

use std::fmt::Write as _;
use std::num::NonZeroI32;
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::AbsolutePath;
use agent_core::ids::ItemId;
use agent_core::state::{CommitId, PrNumber, PullRequest, SecurityCheckState, SecurityState, StageCheckResult, State};
use agent_core::status::ReviewVerdict;

use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::fixture::LogEvents;
use crate::daemon::owner::rounds::{Look, Pulls};
use crate::fixtures::{at, task, team_id, team_state};
use tracing_subscriber::layer::SubscriberExt;

/// A rules file with one `after_pr_published` check `name` that runs `script`.
fn after_publish_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!("[repo.stages]\nafter_pr_published = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n")
}

/// A rig whose lead finishes one item and whose two reviewers approve it.
async fn autopilot_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// A rig whose lead commits the item and then fixes it once, with the given `fix_passes` limit.
async fn fixing_rig(fix_passes: u32) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator(
                "inv-r1",
                "done:VERDICT: APPROVE\\nSUMMARY: fine,verify:VERDICT: APPROVE\\nSUMMARY: fixed",
            ),
            investigator(
                "inv-r2",
                "done:VERDICT: APPROVE\\nSUMMARY: fine,verify:VERDICT: APPROVE\\nSUMMARY: fixed",
            ),
        ],
        fix_passes,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Waits until `task` has at least `count` saved stage records and returns them.
async fn stage_records(rig: &Rig, task: &TaskId, count: usize) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("{count} stage record(s) of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.len() >= count)
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

#[tokio::test]
async fn a_check_after_publishing_runs_on_the_opened_tip() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("opened-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_publish_rules("head", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the check after publishing to record the head", || {
        std::fs::read_to_string(&head).is_ok_and(|text| !text.trim().is_empty())
    })
    .await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let pull = rig.github.pulls().into_iter().next().unwrap();
    let pr_head = rig.remote_tip(&pull.head);
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrPublished);
    assert_eq!(records[0].check.as_str(), "head");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), pr_head);
    assert_eq!(records[0].commit.as_str(), pr_head);
}

#[tokio::test]
async fn the_merge_waits_for_the_checks_after_publishing_and_merges_when_they_pass() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("check-started");
    let release = rig.home.root().join("check-release");
    let script = format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done; exit 0");
    rig.write_rules(&after_publish_rules("wait", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the check after publishing to start", || started.exists())
        .await;
    let state = rig
        .state_where("item 1.1 to be approved or merged", |state| {
            state
                .teams()
                .first()
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. } | ItemPhase::Done { .. }))
        })
        .await;
    let team = state.teams().first().unwrap();
    assert!(
        matches!(
            team.item("1.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::Approved { .. }
        ),
        "the merge waits for the check"
    );
    std::fs::write(&release, "").unwrap();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
}

#[tokio::test]
async fn a_failed_check_after_publishing_sends_the_approved_round_to_a_fix_pass_with_its_output() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let script = "printf 'first line\\nlast line of check output\\n'; exit 3";
    rig.write_rules(&after_publish_rules("fail-check", script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let prompt = rig.prompt(&lead, 2).await;
    let merged = rig.github.pulls()[0].merged;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    assert!(!merged, "a failed check must not merge");
    let commit = records[0].commit.as_str();
    assert!(
        prompt.contains(&format!(
            "The after_pr_published check fail-check of this repository failed at {commit} (failed). Fix the cause on this branch; the check itself is the human's and cannot be changed by a pull request."
        )),
        "{prompt}"
    );
    assert!(prompt.contains("last line of check output"), "{prompt}");
}

#[tokio::test]
async fn a_fixed_tip_runs_the_checks_again_and_then_merges() {
    let mut rig = fixing_rig(5).await;
    let counter = rig.home.root().join("check-runs");
    let head = rig.home.root().join("passing-head");
    let script = format!(
        "echo run >> {counter:?}; if [ \"$(wc -l < {counter:?})\" -eq 1 ]; then echo 'first run failed'; exit 1; fi; git rev-parse HEAD > {head:?}; exit 0"
    );
    rig.write_rules(&after_publish_rules("rerun", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(1));
    assert_eq!(records[1].outcome, StageCheckOutcome::Passed);
    assert_ne!(records[0].commit, records[1].commit);
    assert_eq!(
        std::fs::read_to_string(&head).unwrap().trim(),
        records[1].commit.as_str()
    );
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn without_checks_after_publishing_the_merge_does_not_wait() {
    let mut rig = autopilot_rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
}

/// The pulls of a bare owner, with the real prompts.
async fn pulls_of(owner: &Owner) -> Pulls {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    Pulls {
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

/// A state with one or two approved items on pull request #1.
fn approved_state(two_items: bool) -> State {
    let mut state = team_state();
    let branch: agent_core::ids::BranchName = "security-topic".parse().unwrap();
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::MIN),
        branch: branch.clone(),
        opened_at: at(1),
    };
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let ids: &[&str] = if two_items { &["1.1", "1.2"] } else { &["1.1"] };
        for (position, id) in ids.iter().enumerate() {
            let id: ItemId = id.parse().unwrap();
            let round = format!("round-20261219-09000{position}-test");
            team.open_round(round.parse().unwrap(), Some(id), at(0)).unwrap();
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
                    pr: pr.clone(),
                    reviews: vec![agent_core::state::Review {
                        reviewer: "inv-codex".parse().unwrap(),
                        task: task(4),
                        requested_at: at(1),
                        outcome: agent_core::state::ReviewOutcome::Pending,
                    }],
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
            team.advance_item(
                id,
                ItemPhase::Approved {
                    pr: pr.clone(),
                    reviews,
                },
            )
            .unwrap();
        }
    }
    state
}

/// A daemon with approved item(s), a passed security verdict, an `after_pr_published` check `links` and the reviewed
/// tip of the branch.
async fn stage_owner(
    fix_passes: u32,
    two_items: bool,
) -> (Daemon, Owner, crate::daemon::owner::fixture::Sinks, CommitId) {
    let daemon = Daemon::new(&approved_state(two_items), None);
    daemon.configure(&format!(
        "[security]\ncheck = \"always\"\ndocument = \"threats.md\"\n[review]\nfix_passes = {fix_passes}\n"
    ));
    std::fs::write(daemon.home.root().join("threats.md"), "Read every changed path.").unwrap();
    let rules = daemon.home.rules_dir();
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("team-agents.toml"),
        "[repo.stages]\nafter_pr_published = [{ name = \"links\", run = [\"true\"] }]\n",
    )
    .unwrap();
    let checkout = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &task(1));
    crate::recorded_worktree::create_on_branch(&daemon.home, &checkout, "security-topic", None, "fixture\n");
    super::rig::git(&checkout, &["branch", "main"]);
    let tip: CommitId = super::rig::git(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    super::rig::git(
        &checkout,
        &[
            "update-ref",
            "refs/team-agents/reviewed/security-topic",
            &tip.to_string(),
        ],
    );
    daemon.clock.advance(time::Duration::seconds(10));
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.pulls = Some(pulls_of(&owner).await);
    let ids: &[&str] = if two_items { &["1.1", "1.2"] } else { &["1.1"] };
    for id in ids {
        owner
            .parts
            .state
            .team_mut(&team_id(0))
            .unwrap()
            .item_mut(id.parse().unwrap())
            .unwrap()
            .set_security_check(SecurityCheckState {
                tip: tip.clone(),
                task: Some(task(20)),
                agent: Some("inv-1".parse().unwrap()),
                state: SecurityState::Passed,
                fix_passes: None,
            });
    }
    (daemon, owner, sinks, tip)
}

/// Saves one failed `after_pr_published` check `links` at `tip`, with `log_text` as its log.
async fn save_failed_check(owner: &Owner, tip: &CommitId, log_text: &str) {
    let log = owner.parts.store.home().root().join("links.log");
    std::fs::write(&log, log_text).unwrap();
    let record = StageCheckRecord::new(
        StageName::AfterPrPublished,
        "links".parse().unwrap(),
        tip.clone(),
        StageCheckResult::Failed {
            exit_code: NonZeroI32::new(1).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(5),
    );
    owner.parts.store.save_stage_records(&task(1), &[record]).await.unwrap();
}

/// The approved pull request of the fixture's items.
fn approved_pr(owner: &Owner) -> PullRequest {
    match owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
    {
        ItemPhase::Approved { pr, .. } => pr.clone(),
        other => panic!("item 1.1 is approved: {other:?}"),
    }
}

#[tokio::test]
async fn a_long_check_log_gives_the_finding_a_bounded_tail_and_says_it_was_cut() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(5, false).await;
    let mut log = String::from("very first line\n");
    for line in 0..5000 {
        writeln!(log, "middle line {line} of the check output that fills the log").unwrap();
    }
    log.push_str("the real last line\n");
    save_failed_check(&owner, &tip, &log).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();

    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    let item = owner.parts.state.team(&team).unwrap().item(items[0]).unwrap();
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }), "{:?}", item.phase());
    let entry = &item.findings().unwrap().entries()[0];
    assert!(
        entry.finding.text.contains("the real last line"),
        "{}",
        entry.finding.text
    );
    assert!(
        !entry.finding.text.contains("very first line"),
        "{}",
        entry.finding.text
    );
    assert!(
        entry.finding.text.contains("(earlier log lines omitted)"),
        "{}",
        entry.finding.text
    );
}

/// Gives item `id` one completed fix pass, so that it is approved again with one fix pass spent.
fn complete_one_fix_pass(owner: &mut Owner, team: &TeamId, id: ItemId, pr: &PullRequest) {
    let review = agent_core::state::Review {
        reviewer: "inv-codex".parse().unwrap(),
        task: task(4),
        requested_at: at(3),
        outcome: agent_core::state::ReviewOutcome::Submitted {
            verdict: ReviewVerdict::RequestChanges,
            at: at(3),
        },
    };
    {
        let mut team_mut = owner.parts.state.team_mut(team).unwrap();
        let mut item = team_mut.item_mut(id).unwrap();
        item.send_back_for_stage(review, "claude-1".parse().unwrap(), pr.branch.clone())
            .unwrap();
    }
    let reviews = {
        let mut team_mut = owner.parts.state.team_mut(team).unwrap();
        team_mut
            .advance_item(
                id,
                ItemPhase::InReview {
                    pr: pr.clone(),
                    reviews: vec![agent_core::state::Review {
                        reviewer: "inv-codex".parse().unwrap(),
                        task: task(4),
                        requested_at: at(4),
                        outcome: agent_core::state::ReviewOutcome::Pending,
                    }],
                },
            )
            .unwrap();
        let mut item = team_mut.item_mut(id).unwrap();
        item.submit_review(&task(4), ReviewVerdict::Approve, at(5)).unwrap();
        let ItemPhase::InReview { reviews, .. } = item.phase() else {
            panic!("review phase")
        };
        reviews.clone()
    };
    owner
        .parts
        .state
        .team_mut(team)
        .unwrap()
        .advance_item(
            id,
            ItemPhase::Approved {
                pr: pr.clone(),
                reviews,
            },
        )
        .unwrap();
}

#[tokio::test]
async fn at_the_fix_pass_limit_a_failed_check_holds_the_merge_and_warns_once() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(1, false).await;
    let team = team_id(0);
    let id: ItemId = "1.1".parse().unwrap();
    let pr = approved_pr(&owner);
    complete_one_fix_pass(&mut owner, &team, id, &pr);
    save_failed_check(&owner, &tip, "still broken\nlast line of check output\n").await;
    let lead = owner.lead_of(&team).unwrap();
    let items = vec![id];
    let pulls = owner.pulls.clone().unwrap();
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    for _ in 0..2 {
        assert!(
            !owner
                .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
                .await
                .unwrap(),
            "the failed check holds the merge"
        );
    }

    let item = owner.parts.state.team(&team).unwrap().item(id).unwrap();
    assert!(matches!(item.phase(), ItemPhase::Approved { .. }), "{:?}", item.phase());
    assert_eq!(item.fix_passes().len(), 1);
    let warnings: Vec<_> = logs
        .named("checks_decided")
        .into_iter()
        .filter(|row| {
            row.get("message")
                .is_some_and(|message| message.contains("fix-pass limit"))
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].get("commit").map(String::as_str), Some(tip.as_str()));
}

#[tokio::test]
async fn a_log_cut_inside_a_multibyte_character_keeps_its_last_lines() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(5, false).await;
    let mut log = String::from("very first line\n");
    log.push_str(&"é".repeat(40_000));
    log.push_str("\nline A\nline B\n");
    let cut = log.len() - 64 * 1024;
    assert_eq!(
        log.as_bytes()[cut] & 0xC0,
        0x80,
        "the 64 KiB cut must fall inside a two-byte character"
    );
    save_failed_check(&owner, &tip, &log).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();

    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    let item = owner.parts.state.team(&team).unwrap().item(items[0]).unwrap();
    let entry = &item.findings().unwrap().entries()[0];
    assert!(entry.finding.text.contains("line B"), "{}", entry.finding.text);
    assert!(
        entry.finding.text.contains("(earlier log lines omitted)"),
        "{}",
        entry.finding.text
    );
    assert!(!entry.finding.text.contains("cannot be read"), "{}", entry.finding.text);
}

#[tokio::test]
async fn a_recheck_at_the_fix_pass_limit_records_no_stage_check_finished() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(1, false).await;
    let team = team_id(0);
    let id: ItemId = "1.1".parse().unwrap();
    let pr = approved_pr(&owner);
    complete_one_fix_pass(&mut owner, &team, id, &pr);
    save_failed_check(&owner, &tip, "still broken\nlast line of check output\n").await;
    let lead = owner.lead_of(&team).unwrap();
    let items = vec![id];
    let pulls = owner.pulls.clone().unwrap();
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    for _ in 0..2 {
        assert!(
            !owner
                .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
                .await
                .unwrap(),
            "the failed check holds the merge"
        );
    }

    assert!(
        logs.named("stage_check_finished").is_empty(),
        "{:?}",
        logs.named("stage_check_finished")
    );
    let holds = logs
        .named("checks_decided")
        .into_iter()
        .filter(|row| row.get("outcome").map(String::as_str) == Some("stage_limit_held"))
        .count();
    assert_eq!(holds, 1);
}

#[tokio::test]
async fn a_held_check_is_logged_once_as_a_checks_decided_hold_with_its_task_and_tip() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(1, false).await;
    let team = team_id(0);
    let id: ItemId = "1.1".parse().unwrap();
    let pr = approved_pr(&owner);
    complete_one_fix_pass(&mut owner, &team, id, &pr);
    save_failed_check(&owner, &tip, "still broken\nlast line of check output\n").await;
    let lead = owner.lead_of(&team).unwrap();
    let items = vec![id];
    let pulls = owner.pulls.clone().unwrap();
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    for _ in 0..3 {
        assert!(
            !owner
                .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
                .await
                .unwrap(),
            "the failed check holds the merge"
        );
    }

    assert_eq!(logs.named("stage_check_finished").len(), 0);
    let holds: Vec<_> = logs
        .named("checks_decided")
        .into_iter()
        .filter(|row| row.get("outcome").map(String::as_str) == Some("stage_limit_held"))
        .collect();
    assert_eq!(holds.len(), 1, "{holds:?}");
    assert_eq!(holds[0].get("task").cloned(), Some(lead.task.to_string()));
    assert_eq!(holds[0].get("commit").map(String::as_str), Some(tip.as_str()));
}

/// Saves a failed check whose log is the bytes `bytes`, which need not be UTF-8.
async fn save_failed_check_bytes(owner: &Owner, tip: &CommitId, bytes: &[u8]) {
    let log = owner.parts.store.home().root().join("links.log");
    std::fs::write(&log, bytes).unwrap();
    let record = StageCheckRecord::new(
        StageName::AfterPrPublished,
        "links".parse().unwrap(),
        tip.clone(),
        StageCheckResult::Failed {
            exit_code: NonZeroI32::new(1).unwrap(),
        },
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        at(5),
    );
    owner.parts.store.save_stage_records(&task(1), &[record]).await.unwrap();
}

#[tokio::test]
async fn a_log_with_a_non_utf8_byte_keeps_its_last_lines() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(5, false).await;
    let mut log = b"very first line\n".to_vec();
    log.extend_from_slice(b"stray \xff byte\n");
    log.extend_from_slice(b"line A\nline B\n");
    save_failed_check_bytes(&owner, &tip, &log).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();

    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    let item = owner.parts.state.team(&team).unwrap().item(items[0]).unwrap();
    let entry = &item.findings().unwrap().entries()[0];
    assert!(entry.finding.text.contains("line B"), "{}", entry.finding.text);
    assert!(!entry.finding.text.contains("cannot be read"), "{}", entry.finding.text);
}

/// A rig whose lead finishes one item and whose two reviewers go to sleep without a verdict.
async fn pending_reviewers_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

#[tokio::test]
async fn a_check_after_publishing_runs_while_the_reviewers_have_not_answered() {
    let mut rig = pending_reviewers_rig().await;
    rig.write_rules(&after_publish_rules("head", "exit 0"));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let pull = rig.github.pulls().into_iter().next().unwrap();
    let pr_head = rig.remote_tip(&pull.head);
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrPublished);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].commit.as_str(), pr_head);
}

#[tokio::test]
async fn a_finding_shows_only_the_last_thirty_lines_of_a_log() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(5, false).await;
    let mut log = String::new();
    for line in 0..5000 {
        writeln!(log, "middle line {line} of the check output that fills the log").unwrap();
    }
    save_failed_check(&owner, &tip, &log).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();

    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut Look::default())
            .await
            .unwrap()
    );
    let item = owner.parts.state.team(&team).unwrap().item(items[0]).unwrap();
    let text = &item.findings().unwrap().entries()[0].finding.text;
    assert!(text.contains("middle line 4970 of"), "{text}");
    assert!(!text.contains("middle line 4969 of"), "{text}");
    assert!(
        !text.contains("middle line 4960 of"),
        "a line inside the 64 KiB window but older than the last 30 is shown: {text}"
    );
}

#[tokio::test]
async fn a_failed_check_that_sends_the_item_back_announces_it_is_in_progress() {
    let (_daemon, mut owner, _sinks, tip) = stage_owner(5, false).await;
    save_failed_check(&owner, &tip, "a failure line\n").await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let items: Vec<ItemId> = vec!["1.1".parse().unwrap()];
    let pr = approved_pr(&owner);
    let pulls = owner.pulls.clone().unwrap();
    let mut look = Look::default();

    assert!(
        !owner
            .after_pr_published_ready(&pulls, &team, &lead, &pr, &items, &mut look)
            .await
            .unwrap()
    );
    let announced: Vec<&agent_core::protocol::EventKind> = look
        .events
        .iter()
        .filter(|event| matches!(event, agent_core::protocol::EventKind::ItemStatus { item, status: agent_core::status::ItemStatus::InProgress, .. } if *item == items[0]))
        .collect();
    assert_eq!(announced.len(), 1, "{:?}", look.events);
}
