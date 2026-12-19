//! A verified delivery owns its wait even when no member can work.

use super::*;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, pr, task, team_id, team_state};

fn waiting_delivery() -> agent_core::state::State {
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        for (id, suffix) in [("1.1", "wait"), ("1.2", "ownr")] {
            team.open_round(
                format!("round-20261119-090000-{suffix}").parse().unwrap(),
                Some(id.parse().unwrap()),
                at(1),
            )
            .unwrap();
            team.advance_item(
                id.parse().unwrap(),
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: "agents/claude-1/item".parse().unwrap(),
                },
            )
            .unwrap();
        }
        team.advance_item(
            "1.2".parse().unwrap(),
            ItemPhase::InReview {
                pr: pr(7),
                reviews: Vec::new(),
            },
        )
        .unwrap();
        team.deliver_round(&"round-20261119-090000-wait".parse().unwrap(), pr(7).number)
            .unwrap();
    }
    state
}

#[tokio::test]
async fn waiting_delivery_is_not_unfinished_work_for_the_asleep_watch() {
    let daemon = Daemon::new(&waiting_delivery(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(
        owner.look_at_sleep(&team_id(0)).unwrap().unfinished,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn waiting_delivery_is_not_blocked_work_when_its_member_failed() {
    let mut state = waiting_delivery();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let (_, mut member) = team.find_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Failed).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(
        owner.look_at_sleep(&team_id(0)).unwrap().standings,
        Vec::<Standing>::new()
    );
}

#[tokio::test]
async fn standing_item_line_formats_ended_run_time_in_the_daemon_zone_and_deduplicates_legacy_utc_notices() {
    use agent_core::local_time::Zone;
    use agent_core::state::{Participant, RunEnd};
    use agent_core::status::RunOutcome;

    let mut member = Member::new(task(2), Participant::Normal("claude-1".parse().unwrap()));
    member.begin_run(crate::fixtures::run(1), at(0), None).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(
            at(10),
            RunEnd::Reported {
                outcome: RunOutcome::Failed,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Failed).unwrap();
    let east = Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("valid"));

    let rendered = line_in(Role::Member, &member, east);

    assert_eq!(
        rendered,
        format!(
            "- claude-1 (member, task {}): failed; its last run ended at 2026-11-11 20:15:10 with: STATUS: FAILED",
            task(2)
        )
    );
}

#[tokio::test]
async fn standing_item_saved_utc_notice_is_recognized_as_announced_by_non_utc_daemon() {
    use agent_core::local_time::Zone;
    use agent_core::state::{Participant, RunEnd};
    use agent_core::status::RunOutcome;

    let mut member = Member::new(task(2), Participant::Normal("claude-1".parse().unwrap()));
    member.begin_run(crate::fixtures::run(1), at(0), None).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(
            at(10),
            RunEnd::Reported {
                outcome: RunOutcome::Failed,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Failed).unwrap();
    let east = Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("valid"));
    let standing = Standing {
        item: "1.1".to_owned(),
        member: "claude-1".to_owned(),
        task: task(2),
        line: format!(
            "{}; run {}",
            line_in(Role::Member, &member, east),
            crate::fixtures::run(1)
        ),
        legacy_line: format!(
            "{}; run {}",
            line_in(Role::Member, &member, Zone::Utc),
            crate::fixtures::run(1)
        ),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let saved = format!(
        "Team {} waits with item 1.1 behind failed member claude-1\n{}\n",
        team_id(0),
        standing.legacy_line
    );
    std::fs::write(dir.path().join("notice-1.md"), saved).expect("write saved notice");

    let announced = standing_was_announced(dir.path(), &team_id(0), &standing)
        .await
        .expect("inspect saved notices");

    assert!(announced);
}

fn sleeping_crew(t0: Timestamp) -> agent_core::state::State {
    use agent_core::status::RunOutcome;

    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(
            "round-20261119-090000-aslp".parse().unwrap(),
            Some("1.1".parse().unwrap()),
            t0,
        )
        .unwrap();
        team.advance_item(
            "1.1".parse().unwrap(),
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item".parse().unwrap(),
            },
        )
        .unwrap();
        for n in [1_u32, 2, 3] {
            let (_, mut member) = team.find_mut(&task(n)).unwrap();
            member.begin_run(crate::fixtures::run(n), t0, None).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            member
                .end_run(
                    t0,
                    RunEnd::Reported {
                        outcome: RunOutcome::Sleeping,
                    },
                )
                .unwrap();
            member.transition(TaskStatus::Waiting).unwrap();
        }
    }
    state
}

#[tokio::test]
async fn a_team_is_not_asleep_while_its_reviewer_runs() {
    use std::time::Duration;

    let t0 = at(0);
    let mut state = sleeping_crew(t0);
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let (_, mut reviewer) = team.find_mut(&task(4)).unwrap();
        reviewer.begin_run(crate::fixtures::run(4), t0, None).unwrap();
        reviewer.transition(TaskStatus::Running).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.look_at_sleep(&team_id(0)).unwrap();

    assert_eq!(found.quiet_since, None);
    let may_sleep = Duration::from_hours(1);
    let past_limit = Duration::from_mins(61);
    assert_eq!(
        asleep_step(&found.team(false, past_limit, may_sleep, 0)),
        AsleepStep::Nothing
    );
}

#[tokio::test]
async fn a_team_is_not_asleep_while_its_reviewer_is_queued() {
    use std::time::Duration;

    let t0 = at(0);
    let state = sleeping_crew(t0);
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.look_at_sleep(&team_id(0)).unwrap();

    assert_eq!(found.quiet_since, Some(t0));
    let may_sleep = Duration::from_hours(1);
    let past_limit = Duration::from_mins(61);
    assert_eq!(
        asleep_step(&found.team(false, past_limit, may_sleep, 0)),
        AsleepStep::Nothing
    );
}

#[tokio::test]
async fn the_quiet_time_counts_from_the_end_of_the_last_investigator_run() {
    use std::time::Duration;

    use agent_core::status::RunOutcome;

    let t0 = at(0);
    let inv_ended = at(50 * 60);
    let mut state = sleeping_crew(t0);
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(5, crate::fixtures::investigator("inv-gemini")).with_role(Role::Investigator),
        )
        .unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let (_, mut reviewer) = team.find_mut(&task(4)).unwrap();
        reviewer.begin_run(crate::fixtures::run(4), t0, None).unwrap();
        reviewer.transition(TaskStatus::Running).unwrap();
        reviewer
            .end_run(
                t0,
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        reviewer.transition(TaskStatus::Done).unwrap();

        let (_, mut investigator) = team.find_mut(&task(5)).unwrap();
        investigator.begin_run(crate::fixtures::run(5), t0, None).unwrap();
        investigator.transition(TaskStatus::Running).unwrap();
        investigator
            .end_run(
                inv_ended,
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        investigator.transition(TaskStatus::Done).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.look_at_sleep(&team_id(0)).unwrap();
    assert_eq!(found.quiet_since, Some(inv_ended));

    let may_sleep = Duration::from_hours(1);
    let quiet_at_61 = Duration::try_from(at(61 * 60).as_utc() - found.quiet_since.unwrap().as_utc()).unwrap();
    assert_eq!(
        asleep_step(&found.team(false, quiet_at_61, may_sleep, 0)),
        AsleepStep::Nothing
    );

    let quiet_at_111 = Duration::try_from(at(111 * 60).as_utc() - found.quiet_since.unwrap().as_utc()).unwrap();
    assert_eq!(
        asleep_step(&found.team(false, quiet_at_111, may_sleep, 0)),
        AsleepStep::WakeLead
    );
}

#[tokio::test]
async fn the_quiet_time_counts_from_the_end_of_the_last_reviewer_run() {
    use std::time::Duration;

    use agent_core::status::RunOutcome;

    let t0 = at(0);
    let reviewer_ended = at(50 * 60);
    let mut state = sleeping_crew(t0);
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let (_, mut reviewer) = team.find_mut(&task(4)).unwrap();
        reviewer.begin_run(crate::fixtures::run(4), t0, None).unwrap();
        reviewer.transition(TaskStatus::Running).unwrap();
        reviewer
            .end_run(
                reviewer_ended,
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        reviewer.transition(TaskStatus::Done).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;

    let found = owner.look_at_sleep(&team_id(0)).unwrap();
    assert_eq!(found.quiet_since, Some(reviewer_ended));

    let may_sleep = Duration::from_hours(1);
    let quiet_at_61 = Duration::try_from(at(61 * 60).as_utc() - found.quiet_since.unwrap().as_utc()).unwrap();
    assert_eq!(
        asleep_step(&found.team(false, quiet_at_61, may_sleep, 0)),
        AsleepStep::Nothing
    );

    let quiet_at_111 = Duration::try_from(at(111 * 60).as_utc() - found.quiet_since.unwrap().as_utc()).unwrap();
    assert_eq!(
        asleep_step(&found.team(false, quiet_at_111, may_sleep, 0)),
        AsleepStep::WakeLead
    );
}

#[tokio::test]
async fn a_team_is_not_asleep_while_the_harness_runs_its_gate() {
    use crate::daemon::owner::rounds::publish::OwnGate;

    let t0 = at(0);
    let state = sleeping_crew(t0);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (_, answer) = tokio::sync::oneshot::channel();
    owner.watch.own_gates.insert(
        task(1),
        OwnGate::Running {
            tip: "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
            retry: false,
            answer,
        },
    );

    let found = owner.look_at_sleep(&team_id(0)).unwrap();

    assert_eq!(found.quiet_since, None);
    assert!(found.statuses.contains(&TaskStatus::Running));
}

#[tokio::test]
async fn a_team_whose_own_gate_ran_can_be_asleep() {
    use crate::daemon::owner::rounds::publish::OwnGate;

    let t0 = at(0);
    let state = sleeping_crew(t0);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.watch.own_gates.insert(
        task(1),
        OwnGate::Ran {
            tip: "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
            retry: false,
        },
    );

    let found = owner.look_at_sleep(&team_id(0)).unwrap();

    assert_eq!(found.quiet_since, Some(t0));
}

async fn owner_with_pulls(
    state: &agent_core::state::State,
) -> (
    crate::daemon::owner::fixture::Daemon,
    Owner,
    crate::daemon::owner::fixture::Sinks,
    Pulls,
) {
    use crate::daemon::owner::fixture::Daemon;

    let daemon = Daemon::new(state, None);
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (owner, sinks) = daemon.bare_owner().await;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = Pulls::new(
        std::sync::Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        std::sync::Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    (daemon, owner.with_pulls(pulls.clone()), sinks, pulls)
}

#[tokio::test]
async fn a_queued_own_gate_wakes_no_lead() {
    use crate::daemon::owner::fixture::LogEvents;
    use crate::daemon::owner::rounds::publish::OwnGate;
    use crate::daemon::owner::teams::Look;
    use tracing_subscriber::layer::SubscriberExt;

    for woken in [0, ASLEEP_WAKES] {
        let t0 = at(0);
        let mut state = sleeping_crew(t0);
        {
            use agent_core::status::RunOutcome;

            let mut team = state.team_mut(&team_id(0)).unwrap();
            let (_, mut reviewer) = team.find_mut(&task(4)).unwrap();
            reviewer.begin_run(crate::fixtures::run(4), t0, None).unwrap();
            reviewer.transition(TaskStatus::Running).unwrap();
            reviewer
                .end_run(
                    t0,
                    RunEnd::Reported {
                        outcome: RunOutcome::Sleeping,
                    },
                )
                .unwrap();
            reviewer.transition(TaskStatus::Waiting).unwrap();
        }
        let (daemon, mut owner, _sinks, pulls) = owner_with_pulls(&state).await;
        let (_, answer) = tokio::sync::oneshot::channel();
        owner.watch.own_gates.insert(
            task(1),
            OwnGate::Running {
                tip: "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
                retry: false,
                answer,
            },
        );
        for _ in 0..woken {
            owner.parts.state.escalations_mut().count_asleep_wake(team_id(0));
        }
        let (notices, mut deliveries) = tokio::sync::mpsc::channel(8);
        owner.parts.notices = notices;
        daemon.clock.advance(time::Duration::minutes(10));
        let logs = LogEvents::default();
        {
            let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
            owner
                .wake_sleeping_team(&pulls, &team_id(0), &mut Look::default())
                .await
                .unwrap();
        }

        let asleep_logs: Vec<_> = logs
            .named("checks_decided")
            .into_iter()
            .filter(|row| row.get("outcome").map(String::as_str) == Some("team_asleep"))
            .collect();
        assert!(asleep_logs.is_empty(), "woken {woken}: {asleep_logs:?}");
        assert!(
            matches!(
                deliveries.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "woken {woken}: a notice was queued"
        );
        let notices = std::fs::read_dir(daemon.home.notifications_dir())
            .map(|entries| entries.collect::<Result<Vec<_>, _>>().unwrap())
            .unwrap_or_default();
        assert!(notices.is_empty(), "woken {woken}: notice files were written");
    }
}
