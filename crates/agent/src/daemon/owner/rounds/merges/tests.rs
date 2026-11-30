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
        owner.complete(&about, &[item], &mut Look::default()).await?;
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
    restarted.complete(&about, &[item], &mut Look::default()).await.unwrap();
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
