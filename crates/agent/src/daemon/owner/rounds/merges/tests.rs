//! Persistence boundaries of merge completion and human delivery.

use std::path::Path;
use std::sync::Arc;

use agent_core::state::{ItemPhase, MergeMode, State};
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::settings::Settings;
use agent_runtime::store::StoreError;
use tokio::sync::mpsc;

use super::*;
use crate::daemon::owner::OwnerError;
use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::rounds::PublishError;
use crate::daemon::owner::rounds::rig::{ONE, Rig, investigator, normal};
use crate::fixtures::at;

#[tokio::test]
async fn merge_delivery_waits_for_durable_completion_and_restart_does_not_repeat_it() {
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
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.settings = Arc::clone(&settings);
    let (sender, mut deliveries) = mpsc::channel(8);
    owner.parts.notices = sender;
    let item = "1.1".parse().unwrap();
    let ItemPhase::Approved { pr, .. } = state.team(&team).unwrap().item(item).unwrap().phase() else {
        panic!("expected an approved pull request");
    };
    let lead = owner.lead_of(&team).unwrap();
    let about = About {
        site: Site {
            pulls: &pulls,
            team: &team,
            lead: &lead,
        },
        pr,
        url: "https://github.example.com/octo/example/pull/1",
        now: at(1000),
    };
    let path = daemon.home.state_file();
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let result = async {
        owner.complete(&about, &[item], &mut Look::default(), None).await?;
        owner.save().await
    }
    .await;
    assert!(matches!(result, Err(OwnerError::Store(StoreError::Replace { path: found, .. })) if found == path));
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    drop(owner);
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, saved).unwrap();

    let (mut restarted, _sinks) = daemon.bare_owner().await;
    restarted.parts.settings = settings;
    let (sender, mut deliveries) = mpsc::channel(8);
    restarted.parts.notices = sender;
    restarted
        .complete(&about, &[item], &mut Look::default(), None)
        .await
        .unwrap();
    let notice = deliveries.try_recv().unwrap();
    assert_eq!(notice.notification.title(), "🟣 example");
    let persisted = restarted.parts.store.load().await.unwrap();
    assert!(matches!(
        persisted.team(&team).unwrap().item(item).unwrap().phase(),
        ItemPhase::Done { .. }
    ));
    drop(restarted);
    let (mut restarted, _sinks) = daemon.bare_owner().await;
    let (sender, mut deliveries) = mpsc::channel(8);
    restarted.parts.notices = sender;
    restarted
        .merge_approved(&pulls, &team, &mut Look::default())
        .await
        .unwrap();
    assert!(matches!(deliveries.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn poll_throttling_delays_subsequent_checks_until_poll_interval_passes() {
    let state = State::default();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team = crate::fixtures::team_id(1);
    let pr = PullRequest {
        number: agent_core::state::PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
        branch: "agents/claude-1/task-1".parse().unwrap(),
        opened_at: at(0),
    };
    let t0 = at(100);
    assert!(owner.merged_due(&team, &pr, t0));
    assert!(!owner.merged_due(&team, &pr, at(110)));
    assert!(!owner.merged_due(&team, &pr, at(129)));
    assert!(owner.merged_due(&team, &pr, at(131)));
}

#[tokio::test]
async fn merge_refusal_notifies_the_human_even_if_saving_state_fails() {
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
        format!("{config}\n[merge]\nconflict_passes = 0\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.settings = Arc::clone(&settings);
    let (sender, mut deliveries) = mpsc::channel(8);
    owner.parts.notices = sender;
    let item = "1.1".parse().unwrap();
    let ItemPhase::Approved { pr, .. } = state.team(&team).unwrap().item(item).unwrap().phase() else {
        panic!("expected an approved pull request");
    };
    let lead = owner.lead_of(&team).unwrap();
    let about = About {
        site: Site {
            pulls: &pulls,
            team: &team,
            lead: &lead,
        },
        pr,
        url: "https://github.example.com/octo/example/pull/1",
        now: at(1000),
    };
    let key = (team.clone(), pr.number);
    let head = "a".repeat(40).parse().unwrap();
    let error = GitHubError::Status {
        operation: agent_runtime::github::GitHubOperation::MergePullRequest,
        status: 405,
        reason: agent_runtime::github::Rejection::NotAllowed,
        retry_after: None,
        message: "Pull Request is not mergeable".to_owned(),
    };

    let path = daemon.home.state_file();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let Err(err) = owner
        .decide_merge_refusal(&about, &head, MergeRefusalKind::Other, &key, &error)
        .await
    else {
        panic!("state save should fail");
    };
    let PublishError::Owner(owner_err) = err else {
        panic!("expected PublishError::Owner, got {err:?}");
    };
    let OwnerError::Store(StoreError::Replace { path: failed_path, .. }) = *owner_err else {
        panic!("expected OwnerError::Store(StoreError::Replace), got {owner_err:?}");
    };
    assert_eq!(failed_path, path);

    let notice = deliveries.try_recv().expect("human delivery was sent");
    assert!(notice.notification.body().contains("could not be merged"));
    assert!(owner.parts.state.escalations().is_refused(&team, pr.number));

    std::fs::remove_dir(&path).unwrap();
}

#[tokio::test]
async fn resend_only_open_rounds_once_per_member() {
    use crate::daemon::team::BusNotice;
    use crate::fixtures::{run, task, team_id, team_state};
    use agent_core::state::NewRun;
    use agent_core::status::TaskStatus;

    for (ends, expected_count) in [
        ([None, None], 1),
        ([Some(RoundEnd::Abandoned), Some(RoundEnd::Abandoned)], 0),
        ([Some(RoundEnd::Abandoned), None], 1),
    ] {
        let mut state = team_state();
        let team_id = team_id(0);
        let rounds: [agent_core::ids::RoundId; 2] = [
            "round-20261119-090000-one1".parse().unwrap(),
            "round-20261119-090001-two2".parse().unwrap(),
        ];
        {
            let mut team = state.team_mut(&team_id).unwrap();
            for (id, round) in ["1.1", "1.2"].into_iter().zip(&rounds) {
                let item = id.parse().unwrap();
                team.open_round(round.clone(), Some(item), at(10)).unwrap();
                team.advance_item(
                    item,
                    ItemPhase::InProgress {
                        assignee: "claude-1".parse().unwrap(),
                        branch: format!("agents/claude-1/item-{id}").parse().unwrap(),
                    },
                )
                .unwrap();
            }
            team.begin_run(
                &task(2),
                NewRun {
                    id: run(2),
                    at: at(11),
                    session: None,
                    rounds: rounds.to_vec(),
                },
            )
            .unwrap();
            {
                let (_, mut member) = team.find_mut(&task(2)).unwrap();
                member.transition(TaskStatus::Running).unwrap();
                member
                    .end_run(
                        at(12),
                        RunEnd::Reported {
                            outcome: RunOutcome::Done,
                        },
                    )
                    .unwrap();
                member.transition(TaskStatus::Waiting).unwrap();
            }
            for (round, end) in rounds.iter().zip(ends) {
                if let Some(end) = end {
                    team.close_round(round, at(13), end).unwrap();
                }
            }
        }
        let daemon = Daemon::new(&state, None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.resend_finished_members(&team_id).unwrap();
        let expected = Outbound {
            team: team_id,
            job: BusJob::Tell {
                to: "inv-opus".parse().unwrap(),
                notice: BusNotice::MemberFinished {
                    member: "claude-1".parse().unwrap(),
                    item: Some("1.1".parse().unwrap()),
                    branch: "agents/claude-1/item-1.1".parse().unwrap(),
                },
            },
        };
        assert_eq!(
            owner.outbox.iter().cloned().collect::<Vec<_>>(),
            vec![expected; expected_count],
            "{ends:?}"
        );
    }
}

// Rule (#555): only a member whose newest run ended DONE is told again; a run that ended otherwise, or one still going,
// says nothing to the lead.
#[tokio::test]
async fn resend_skips_a_member_whose_newest_run_did_not_end_done() {
    use crate::fixtures::{run, task, team_id, team_state};
    use agent_core::state::NewRun;
    use agent_core::status::TaskStatus;

    for ending in [
        Some(RunOutcome::Sleeping),
        Some(RunOutcome::Questions),
        Some(RunOutcome::Failed),
        None,
    ] {
        let mut state = team_state();
        let team_id = team_id(0);
        let round: agent_core::ids::RoundId = "round-20261119-090000-one1".parse().unwrap();
        {
            let mut team = state.team_mut(&team_id).unwrap();
            let item = "1.1".parse().unwrap();
            team.open_round(round.clone(), Some(item), at(10)).unwrap();
            team.advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: "agents/claude-1/item-1.1".parse().unwrap(),
                },
            )
            .unwrap();
            team.begin_run(
                &task(2),
                NewRun {
                    id: run(2),
                    at: at(11),
                    session: None,
                    rounds: vec![round.clone()],
                },
            )
            .unwrap();
            let (_, mut member) = team.find_mut(&task(2)).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            if let Some(outcome) = ending {
                member.end_run(at(12), RunEnd::Reported { outcome }).unwrap();
            }
        }
        let daemon = Daemon::new(&state, None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.resend_finished_members(&team_id).unwrap();
        assert_eq!(owner.outbox.len(), 0, "newest run ended {ending:?}");
    }
}

#[tokio::test]
async fn resend_finished_members_is_skipped_for_per_item_team() {
    use crate::fixtures::{LIST, investigator, member, normal, repo, run, task, team_id, worker};
    use agent_core::config::PublicationMode;
    use agent_core::state::{Crew, MergeMode, NewRun, State, TaskListText, Team, TeamMembers};
    use agent_core::status::TaskStatus;

    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: vec![member(3, worker("glm-1"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    team.record_publication(PublicationMode::PerItem);
    let mut state = State::new();
    state.insert_team(team).unwrap();
    let team_id = team_id(0);
    let round: agent_core::ids::RoundId = "round-20261205-010000-pi01".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id).unwrap();
        let item = "1.1".parse().unwrap();
        team.open_round(round.clone(), Some(item), at(10)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1.1".parse().unwrap(),
            },
        )
        .unwrap();
        team.begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(11),
                session: None,
                rounds: vec![round],
            },
        )
        .unwrap();
        let (_, mut member) = team.find_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
            .end_run(
                at(12),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.resend_finished_members(&team_id).unwrap();
    assert!(
        owner.outbox.is_empty(),
        "expected no resends for PerItem team, got {:?}",
        owner.outbox
    );
}

#[tokio::test]
async fn closed_pr_observations_discard_conflict_base_snapshots() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();
    rig.github.closed_by_a_human(1);
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.settings = settings;
    let ItemPhase::InReview { pr, .. } = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase()
    else {
        panic!("expected a pull request in review");
    };
    let lead = owner.lead_of(&team).unwrap();
    let checkout = daemon.home.worktree_dir(&lead.repo, &lead.task);
    crate::recorded_worktree::create(&daemon.home, &checkout, "Original\n");
    crate::daemon::owner::rounds::rig::git(
        &checkout,
        &["remote", "add", "origin", "https://github.com/octo/example.git"],
    );
    let tip = "a".repeat(40).parse().unwrap();
    let key = (team.clone(), pr.number);
    owner.watch.conflict_bases.insert(key.clone(), tip);
    owner
        .complete_merged_elsewhere(&pulls, &team, &mut Look::default())
        .await
        .unwrap();
    assert!(!owner.watch.conflict_bases.contains_key(&key));

    owner
        .watch
        .conflict_bases
        .insert(key.clone(), "b".repeat(40).parse().unwrap());
    owner
        .try_merge(
            Site {
                pulls: &pulls,
                team: &team,
                lead: &lead,
            },
            pr,
            at(1000),
            None,
        )
        .await
        .unwrap();
    assert!(!owner.watch.conflict_bases.contains_key(&key));
}

#[tokio::test]
async fn carried_rounds_recognize_recorded_squashes_and_keep_named_and_first_parent_guards() {
    let state = crate::fixtures::team_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team_id = crate::fixtures::team_id(0);
    let lead = owner.lead_of(&team_id).unwrap();
    let path = daemon.home.worktree_dir(&lead.repo, &lead.task);
    std::fs::create_dir_all(&path).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test Agent",
                "-c",
                "user.email=agent@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&path)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "--allow-empty", "-q", "-m", "base"]);
    git(&["switch", "-q", "-c", "item"]);
    for file in ["first.txt", "second.txt"] {
        std::fs::write(path.join(file), file).unwrap();
        git(&["add", file]);
        git(&["commit", "-q", "-m", file]);
    }
    let head: agent_core::state::CommitId = git(&["rev-parse", "HEAD"]).parse().unwrap();
    git(&["switch", "-q", "main"]);
    git(&["merge", "--squash", "item"]);
    git(&["commit", "-q", "-m", "squashed work"]);
    let base: agent_core::state::CommitId = git(&["rev-parse", "HEAD"]).parse().unwrap();
    let first = "1.1".parse().unwrap();
    let item = "1.2".parse().unwrap();
    let round: RoundId = "round-20261119-090000-crry".parse().unwrap();
    {
        let mut team = owner.parts.state.team_mut(&team_id).unwrap();
        team.open_round("round-20261119-080000-mrgd".parse().unwrap(), Some(first), at(1))
            .unwrap();
        team.advance_item(
            first,
            ItemPhase::InProgress {
                assignee: "inv-opus".parse().unwrap(),
                branch: crate::fixtures::pr(1).branch,
            },
        )
        .unwrap();
        team.advance_item(
            first,
            ItemPhase::InReview {
                pr: crate::fixtures::pr(1),
                reviews: Vec::new(),
            },
        )
        .unwrap();
        {
            let mut progress = team.item_mut(first).unwrap();
            progress
                .complete_merged_by_human(&crate::fixtures::pr(1), at(50))
                .unwrap();
            progress.record_merge(&head, Some(&base)).unwrap();
        }
        team.open_round(round.clone(), Some(item), at(60)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "item".parse().unwrap(),
            },
        )
        .unwrap();
    }
    owner.base_tips.open();
    owner.base_tips.keep(&lead.repo, &"main".parse().unwrap(), &base);
    let found = owner.carried_rounds_after_merge(&team_id, &lead, &[]).await.unwrap();
    assert_eq!(found, vec![(item, round.clone())]);

    git(&["switch", "-q", "item"]);
    git(&["commit", "--allow-empty", "-q", "-m", "later work"]);
    assert_eq!(
        owner
            .carried_rounds_after_merge(&team_id, &lead, &[item])
            .await
            .unwrap(),
        Vec::new()
    );
    git(&["reset", "--hard", "main~1"]);
    assert_eq!(
        owner.carried_rounds_after_merge(&team_id, &lead, &[]).await.unwrap(),
        Vec::new()
    );
    assert_eq!(
        owner
            .carried_rounds_after_merge(&team_id, &lead, &[item])
            .await
            .unwrap(),
        vec![(item, round)]
    );
}
