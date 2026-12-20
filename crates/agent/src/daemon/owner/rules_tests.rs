//! Repository rules read by the owner: `[limits]` project keys, `[restart] session` and `[session] max_context`
//! apply to the team's repository while another repository keeps the global value.

use std::num::NonZeroU64;

use agent_core::decide::visible::RunPermit;
use agent_core::ids::{ItemId, RoundId};
use agent_core::kinds::Role;
use agent_core::state::{ItemPhase, NewRun, RunEnd, State, WakeDelivery};
use agent_core::status::{RunOutcome, TaskStatus};

use super::Located;
use super::fixture::{Daemon, pair_state};
use crate::fixtures::{at, pr, repo, run, solo_state, task, team_id, team_state};

/// Writes the rules file of the repository `team-agents` before the owner reads the configuration.
fn write_rules(daemon: &Daemon, text: &str) {
    let path = daemon.home.rules_dir().join("team-agents.toml");
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A team state with task 2 working on item 1.1 in an open round whose run started at `at(10)`.
fn round_state() -> State {
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let item: ItemId = "1.1".parse().unwrap();
    let mut state = team_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(round.clone(), Some(item), at(1)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1-1".parse().unwrap(),
            },
        )
        .unwrap();
    }
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: vec![round],
            },
        )
        .unwrap();
    state
}

#[tokio::test]
async fn round_minutes_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&round_state(), None);
    write_rules(&daemon, "[limits]\nround_minutes = 120\n");
    daemon.clock.advance(time::Duration::minutes(125));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.cut_overdue_round(&task(2));

    let cut = owner
        .overdue_cuts
        .get(&task(2))
        .expect("the round is cut by the rules file");
    assert_eq!(cut.limit, 120);
}

/// A solo lead with an open pull request whose run ended after two hours of work.
fn due_solo_state() -> State {
    let mut state = solo_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let round: RoundId = "round-20261115-090000-shft".parse().unwrap();
        let item: ItemId = "1.1".parse().unwrap();
        team.open_round(round.clone(), Some(item), at(0)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item-1-1".parse().unwrap(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pr(1),
                reviews: Vec::new(),
            },
        )
        .unwrap();
        team.begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(0),
                session: None,
                rounds: vec![round],
            },
        )
        .unwrap();
    }
    let mut lead = state.find_task_mut(&task(1)).unwrap().1;
    lead.transition(TaskStatus::Running).unwrap();
    lead.end_run(at(7200), RunEnd::Stopped).unwrap();
    lead.transition(TaskStatus::Queued).unwrap();
    state
}

#[tokio::test]
async fn lead_shift_minutes_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&due_solo_state(), None);
    daemon.configure("[limits]\nlead_shift_minutes = 0\n[replacement]\nagents = [\"claude-1\", \"claude-2\"]");
    write_rules(&daemon, "[limits]\nlead_shift_minutes = 120\n");
    daemon.clock.advance(time::Duration::minutes(120));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.check_lead_shifts().await.unwrap();

    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-2",
        "the rules file enables the shift while the global limit is zero"
    );
}

/// A team whose tasks wait, so that idle removal is not held by a running task.
fn sleeping_pair_state() -> State {
    let mut state = pair_state();
    for n in [1, 2] {
        if let Some((_, mut member)) = state.find_task_mut(&task(n)) {
            member.transition(TaskStatus::Running).unwrap();
            member.transition(TaskStatus::Waiting).unwrap();
        }
    }
    state
}

#[tokio::test]
async fn idle_team_minutes_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&sleeping_pair_state(), None);
    daemon.configure("[limits]\nidle_team_minutes = 0\n");
    write_rules(&daemon, "[limits]\nidle_team_minutes = 1\n");
    for n in [1, 2] {
        let path = daemon.home.worktree_dir(&repo(), &task(n));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("draft.txt"), "work").unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::minutes(2));

    owner.check_idle_teams().await.unwrap();

    assert_eq!(
        owner.parts.state.teams().len(),
        0,
        "the rules file enables idle removal while the global limit is off"
    );
}

/// A team with an open round and member task 2 on a first run without a round that started at `at(10)`.
fn idle_run_state() -> State {
    let mut state = team_state();
    let round: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round, Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .begin_run(run(1), at(10), None)
        .unwrap();
    state
}

#[tokio::test]
async fn idle_run_minutes_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&idle_run_state(), None);
    daemon.configure("[limits]\nidle_run_minutes = 0\n");
    write_rules(&daemon, "[limits]\nidle_run_minutes = 5\n");
    daemon.clock.advance(time::Duration::minutes(10));
    let (owner, _sinks) = daemon.bare_owner().await;

    assert_eq!(
        owner.run_permitted(&task(2), &[]).unwrap(),
        RunPermit::OutsideRound,
        "the rules file bounds the first idle run while the global bound is off"
    );
}

#[tokio::test]
async fn wake_ups_per_message_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&solo_state(), None);
    daemon.configure("[limits]\nwake_ups_per_message = 1\n");
    write_rules(&daemon, "[limits]\nwake_ups_per_message = 5\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let message = NonZeroU64::new(7).unwrap();

    owner.hold_shift_notice(&task(1), message);

    assert_eq!(
        owner.parts.state.wake_delivery(&task(1)),
        Some(WakeDelivery::Delivered {
            message: Some(message),
            count: 5,
        })
    );
}

/// A team with task 2 in a session that ended twice in a row on its turn limit.
fn turn_limit_state() -> State {
    let mut state = team_state();
    for number in [1, 2] {
        let mut member = state.find_task_mut(&task(2)).unwrap().1;
        member.transition(TaskStatus::Running).unwrap();
        member
            .begin_run(run(number), at(10 * number), Some("ses-1".parse().unwrap()))
            .unwrap();
        member.end_run(at(10 * number + 5), RunEnd::TurnLimit).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    state
}

#[tokio::test]
async fn turn_limit_resumes_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&turn_limit_state(), None);
    daemon.configure("[limits]\nturn_limit_resumes = 0\n");
    write_rules(&daemon, "[limits]\nturn_limit_resumes = 2\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let (status, notice) = owner.turn_limit(&task(2)).unwrap();

    assert_eq!(status, TaskStatus::Queued);
    assert!(notice.is_none());
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert!(
        member.renewals().is_none(),
        "two turn-limit endings are still resumed in the same session"
    );
}

/// A solo state in an open round whose run was going in session `ses-1`, as after a daemon stop or crash.
fn cut_in_round_state() -> State {
    let round: RoundId = "round-20261123-111025-aaaa".parse().unwrap();
    let mut state = solo_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: Some("ses-1".parse().unwrap()),
                rounds: vec![round],
            },
        )
        .unwrap();
    state
}

#[tokio::test]
async fn restart_session_comes_from_the_repository_rules_during_recovery() {
    let daemon = Daemon::new(&cut_in_round_state(), None);
    write_rules(&daemon, "[restart]\nsession = \"same\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.recover().await.unwrap();

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert!(
        member.renewals().is_none(),
        "the rules file keeps the session while the global default starts a new one"
    );
}

#[tokio::test]
async fn restart_session_comes_from_the_repository_rules_after_a_stop() {
    let mut state = cut_in_round_state();
    {
        let mut member = state.find_task_mut(&task(1)).unwrap().1;
        member.end_run(at(20), RunEnd::NoStatus { exit_code: None }).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    write_rules(&daemon, "[restart]\nsession = \"same\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = Located {
        team: team_id(0),
        role: Role::Solo,
        agent: "claude-1".to_owned(),
    };

    owner.begin_session_after_stop(&task(1), &located).unwrap();

    assert!(
        owner
            .parts
            .state
            .find_task(&task(1))
            .unwrap()
            .member
            .renewals()
            .is_none(),
        "the rules file keeps the session while the global default starts a new one"
    );
}

/// A solo state whose task 1 ran once in session `ses-1` and ended reported done, queued for its next run.
fn session_after_run_state() -> State {
    let mut state = solo_state();
    let mut member = state.find_task_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(run(1), at(10), Some("ses-1".parse().unwrap()))
        .unwrap();
    member
        .end_run(
            at(20),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    state
}

#[tokio::test]
async fn session_max_context_comes_from_the_repository_rules() {
    let daemon = Daemon::new(&session_after_run_state(), None);
    write_rules(&daemon, "[session]\nmax_context = 500\n");
    let run_dir = daemon.home.run_dir(&task(1), &run(1));
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(
        run_dir.join("outcome.json"),
        r#"{"last_context":1000,"final_message":null}"#,
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let renewed = owner.renew_for_context(&task(1)).await.unwrap();

    assert!(renewed, "the rules file's smaller bound starts the session anew");
}

#[tokio::test]
async fn without_rules_the_owner_keeps_the_global_limits() {
    let daemon = Daemon::new(&round_state(), None);
    daemon.clock.advance(time::Duration::minutes(125));
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.cut_overdue_round(&task(2));

    assert!(owner.overdue_cuts.is_empty());
}

/// A solo state whose task 1 was woken once for message 7 and has not read it yet.
fn woken_once_state() -> State {
    let mut state = solo_state();
    let message = NonZeroU64::new(7).unwrap();
    state.record_wake_delivery(
        task(1),
        Some(WakeDelivery::Pending {
            message: Some(message),
            count: 1,
        }),
    );
    state
}

#[tokio::test]
async fn wake_member_uses_the_repository_wake_ups_per_message() {
    let daemon = Daemon::new(&woken_once_state(), None);
    daemon.configure("[limits]\nwake_ups_per_message = 1\n");
    write_rules(&daemon, "[limits]\nwake_ups_per_message = 5\n");
    let bus = daemon.home.root().join("bus");
    std::fs::create_dir_all(&bus).unwrap();
    std::fs::write(
        bus.join("messages.jsonl"),
        "{\"id\":7,\"from\":\"human\",\"to\":\"claude-1\"}\n",
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut look = super::teams::Look::default();

    let wake = owner.wake_member(&team_id(0), &task(1), &mut look).await.unwrap();

    assert_eq!(wake, super::wakes::Wake::Queued);
    assert_eq!(
        owner.parts.state.wake_delivery(&task(1)),
        Some(WakeDelivery::Pending {
            message: Some(NonZeroU64::new(7).unwrap()),
            count: 2,
        }),
        "the rules file allows one more wake-up while the global limit is spent"
    );
}

#[tokio::test]
async fn investigator_run_permit_uses_the_repository_idle_run_minutes() {
    use std::os::unix::fs::PermissionsExt;

    use agent_core::state::InvestigationRecord;

    let dir = tempfile::tempdir().unwrap();
    let bus = dir.path().join("bus");
    std::fs::write(
        &bus,
        "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-get) cat \"$root/request.json\";;\n*) exit 1;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let request = serde_json::json!({
        "id": 1,
        "from_agent": "claude-2",
        "from_task": task(2),
        "branch": "main",
        "question": "help",
        "status": "running",
        "inv_task": task(5),
        "file": dir.path().join("answer.md"),
    });
    std::fs::write(dir.path().join("request.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    let mut state = idle_run_state();
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(5, crate::fixtures::investigator("inv-1")),
        )
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_investigation(InvestigationRecord {
            id: std::num::NonZeroU32::MIN,
            task: task(5),
            started: at(5),
            failed_with: Vec::new(),
        });
    let daemon = Daemon::new(&state, Some(&bus));
    daemon.configure("[limits]\nidle_run_minutes = 0\n");
    write_rules(&daemon, "[limits]\nidle_run_minutes = 5\n");
    daemon.clock.advance(time::Duration::minutes(10));
    let (owner, _sinks) = daemon.bare_owner().await;

    assert_eq!(
        owner.run_permit_of(&task(5), &[]).await.unwrap(),
        RunPermit::OutsideRound,
        "the rules file bounds the asker's first idle run while the global bound is off"
    );
}

#[tokio::test]
async fn turn_limit_climbs_with_the_repository_turn_limit_resumes() {
    let daemon = Daemon::new(&turn_limit_state(), None);
    daemon.configure("[limits]\nturn_limit_resumes = 5\n");
    write_rules(&daemon, "[limits]\nturn_limit_resumes = 0\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let (status, notice) = owner.turn_limit(&task(2)).unwrap();

    assert_eq!(status, TaskStatus::Queued);
    assert!(notice.is_none());
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert!(
        member.renewals().is_some(),
        "the rules file exhausts the turn-limit resumes and starts a new session"
    );
}

#[tokio::test]
async fn idle_scan_does_not_save_when_every_limit_is_zero() {
    let daemon = Daemon::new(&solo_state(), None);
    daemon.configure("[limits]\nidle_team_minutes = 0\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let path = daemon.home.state_file();
    std::fs::write(&path, "unchanged").unwrap();

    owner.check_idle_teams().await.unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "unchanged");
}
