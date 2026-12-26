//! `agent unhold`: the human lifts the hold a provider put on an agent, or on every agent of an account. The agents
//! lifted take new runs at once; the others stay held until their return; a name the configuration does not have is
//! refused and changes nothing (#1203).

use agent_core::config::AccountName;
use agent_core::decide::limit::Limit;
use agent_core::ids::AgentName;
use agent_core::protocol::{Command, FailureKind, Reply, StatusRequest, UnholdRequest};
use agent_core::state::{AccountPause, Crew, MergeMode, State, TaskListText, Team, Timestamp};
use agent_core::status::TaskStatus;

use super::fixture::Daemon;
use crate::client::ClientError;
use crate::fixtures::{LIST, at, member, normal, repo, task, team_id};

/// A week after the clock's start: the return the provider named, far beyond every wait of these tests.
fn next_week() -> Timestamp {
    at(7 * 24 * 60 * 60)
}

fn name(text: &str) -> AgentName {
    text.parse().unwrap()
}

/// Three queued solo tasks that never ran: 1 of `claude-1` and 2 of `claude-2`, of the account `claude-main`, and 3 of
/// `other-1`, of `other-main`; their provider refused all three agents until next week.
fn three_refused_tasks() -> State {
    let mut state = State::new();
    for (id, n, agent) in [(0, 1, "claude-1"), (1, 2, "claude-2"), (2, 3, "other-1")] {
        let team = Team::new(
            team_id(id),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            Crew::solo(member(n, normal(agent))).unwrap(),
        );
        state.insert_team(team).unwrap();
        state.record_refused_until(name(agent), Some(next_week()));
    }
    state
}

/// A daemon of [`three_refused_tasks`] whose agents have their accounts and do their work at once.
fn daemon_with(state: &State) -> Daemon {
    let daemon = Daemon::new(state, None);
    let path = daemon.config_file();
    let mut text = std::fs::read_to_string(&path).unwrap();
    for agent in ["claude-1", "claude-2"] {
        let header = format!("[agents.{agent}]\ncli = \"claude\"\n");
        assert!(text.contains(&header), "{text}");
        text = text.replace(&header, &format!("{header}account = \"claude-main\"\n"));
    }
    let tiers = "normal = [\"claude-1\", \"claude-2\"]";
    assert!(text.contains(tiers), "{text}");
    let text = text.replace(tiers, "normal = [\"claude-1\", \"claude-2\", \"other-1\"]");
    std::fs::write(
        &path,
        format!(
            "{text}\n[agents.other-1]\ncli = \"claude\"\naccount = \"other-main\"\n\
             [accounts.claude-main]\nowner = \"claude\"\n[accounts.other-main]\nowner = \"other\"\n"
        ),
    )
    .unwrap();
    for n in 1..=3 {
        daemon.scenario(n, "done");
    }
    daemon
}

fn unhold(text: &str) -> Command {
    Command::Unhold(UnholdRequest { name: name(text) })
}

/// Lets the daemon make two passes of its loop, in which it starts what may start.
async fn after_an_admission_pass(daemon: &Daemon) {
    for _ in 0..2 {
        daemon
            .ask(Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
    }
}

fn runs_of(state: &State, n: u32) -> usize {
    state.find_task(&task(n)).unwrap().member.runs().len()
}

// Rule: the hold of every agent of the account named is lifted and its tasks start; an agent of another account stays
// held, and its task stays queued.
#[tokio::test]
async fn unhold_of_an_account_lifts_its_agents_and_their_tasks_start() {
    let mut daemon = daemon_with(&three_refused_tasks());
    daemon.start().await;
    after_an_admission_pass(&daemon).await;
    assert_eq!(
        runs_of(&daemon.state(), 1),
        0,
        "a refused agent's task waits before the unhold"
    );

    let reply = daemon.ask(unhold("claude-main")).await.unwrap();

    assert_eq!(
        reply,
        Reply::Unheld {
            agents: vec![name("claude-1"), name("claude-2")],
            account_pause_ended: false,
        }
    );
    let state = daemon
        .state_where("tasks 1 and 2 to run", |state| {
            runs_of(state, 1) > 0 && runs_of(state, 2) > 0
        })
        .await;
    assert_eq!(state.refused_until(&name("claude-1")), None);
    assert_eq!(state.refused_until(&name("claude-2")), None);
    assert_eq!(state.refused_until(&name("other-1")), Some(next_week()));
    assert_eq!(runs_of(&state, 3), 0);
    assert_eq!(state.find_task(&task(3)).unwrap().member.status(), TaskStatus::Queued);
    daemon.stop().await.unwrap();
}

// Rule: naming one agent lifts only that agent, not the other agents of its account.
#[tokio::test]
async fn unhold_of_an_agent_lifts_only_that_agent() {
    let mut daemon = daemon_with(&three_refused_tasks());
    daemon.start().await;

    let reply = daemon.ask(unhold("claude-1")).await.unwrap();

    assert_eq!(
        reply,
        Reply::Unheld {
            agents: vec![name("claude-1")],
            account_pause_ended: false,
        }
    );
    let state = daemon.state_where("task 1 to run", |state| runs_of(state, 1) > 0).await;
    assert_eq!(state.refused_until(&name("claude-2")), Some(next_week()));
    assert_eq!(runs_of(&state, 2), 0);
    daemon.stop().await.unwrap();
}

// Rule: the pause of the account named ends with its agents' holds, and the reply says so.
#[tokio::test]
async fn unhold_of_a_paused_account_ends_its_pause() {
    let mut state = three_refused_tasks();
    let account: AccountName = "claude-main".parse().unwrap();
    state.record_account_pause(
        account.clone(),
        Some(AccountPause {
            until: next_week(),
            reason: Limit::Quota { reset_in: None },
        }),
    );
    let mut daemon = daemon_with(&state);
    daemon.start().await;

    let reply = daemon.ask(unhold("claude-main")).await.unwrap();

    assert_eq!(
        reply,
        Reply::Unheld {
            agents: vec![name("claude-1"), name("claude-2")],
            account_pause_ended: true,
        }
    );
    let state = daemon
        .state_where("tasks 1 and 2 to run", |state| {
            runs_of(state, 1) > 0 && runs_of(state, 2) > 0
        })
        .await;
    assert!(state.account_pause(&account).is_none());
    daemon.stop().await.unwrap();
}

// Rule: an agent that is not held is named in no line of the reply, and nothing changes.
#[tokio::test]
async fn unhold_of_an_agent_that_is_not_held_lifts_nothing() {
    let mut state = three_refused_tasks();
    state.record_refused_until(name("claude-1"), None);
    let mut daemon = daemon_with(&state);
    daemon.start().await;

    let reply = daemon.ask(unhold("claude-1")).await.unwrap();

    assert_eq!(
        reply,
        Reply::Unheld {
            agents: Vec::new(),
            account_pause_ended: false,
        }
    );
    assert_eq!(daemon.state().refused_until(&name("claude-2")), Some(next_week()));
    daemon.stop().await.unwrap();
}

// Rule: a name that is neither an agent, an investigator nor an account is refused as not found, and every hold stays.
#[tokio::test]
async fn unhold_of_an_unknown_name_is_refused_and_changes_nothing() {
    let mut daemon = daemon_with(&three_refused_tasks());
    daemon.start().await;

    let answer = daemon.ask(unhold("nobody-here")).await;

    assert!(
        matches!(&answer, Err(ClientError::Refused(failure)) if failure.kind == FailureKind::NotFound
            && failure.message.contains("nobody-here")),
        "{answer:?}"
    );
    let state = daemon.state();
    for agent in ["claude-1", "claude-2", "other-1"] {
        assert_eq!(state.refused_until(&name(agent)), Some(next_week()), "{agent}");
    }
    daemon.stop().await.unwrap();
}
