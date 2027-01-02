//! The drain asked by a waiting restart: a lease in memory holds queued tasks and pool requests, and ends by itself.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use agent_core::protocol::Reply;
use agent_core::state::{Crew, MergeMode, State, TaskListText, Team};
use agent_core::status::TaskStatus;
use tracing_subscriber::layer::SubscriberExt;

use super::fixture::{Daemon, reviewed_pair_state};
use super::teams::Served;
use crate::fixtures::{LIST, at, member, normal, repo, task, team_id};

use crate::fixtures::{investigator, pr, review, team_state};
use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::Obligation;
use agent_core::ids::AgentName;
use agent_core::ids::{RoundId, TaskId};
use agent_core::kinds::Role;
use agent_core::protocol::Command;
use agent_core::state::{ItemPhase, SecurityCheckState, SecurityState};
use agent_core::status::ReviewVerdict;
use agent_runtime::agentbus::RequestId;

/// The structured fields of the events a test looks at, as the subscriber receives them.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The fields of one event.
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

impl Events {
    /// The messages of the events seen so far.
    fn messages(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|fields| fields.get("message").cloned())
            .collect()
    }
}

/// A state of one solo queued task 1 of `claude-1`.
fn solo_queued_state() -> State {
    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// A bus whose queue holds request 1 of `claude-1`'s task 1, and that writes the arguments of every claim to `claims`
/// beside itself.
fn bus_with_one_request(dir: &Path) -> std::path::PathBuf {
    let bus = dir.join("bus");
    std::fs::write(
        &bus,
        r#"#!/bin/sh
case "$*" in
 *helper-list*) printf '%s\n' '[{"id":1,"from":"claude-1","from_task":"task-20261122-120000-aaaa","repo":"team-agents","branch":"main","status":"queued"}]' ;;
 *helper-next*) echo "$*" >> "$(dirname "$0")/claims" ;;
 *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    bus
}

/// The names of the pool workers the daemon claimed a request for, from the bus of `scripts`.
fn claims(scripts: &Path) -> String {
    std::fs::read_to_string(scripts.join("claims")).unwrap_or_default()
}

/// Adds the pool worker `claude-pool` to the tiers of `daemon`.
fn with_pool_worker(daemon: &Daemon) {
    let path = daemon.home.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.replace("[tiers]", "[agents.claude-pool]\ncli = \"claude\"\n[tiers]");
    let text = text.replace(
        "normal = [\"claude-1\", \"claude-2\"]",
        "normal = [\"claude-1\", \"claude-2\"]\nworkers = [\"claude-pool\"]",
    );
    std::fs::write(&path, text).unwrap();
}

#[tokio::test]
async fn a_drain_ends_by_itself_when_its_lease_runs_out() {
    let daemon = Daemon::new(&solo_queued_state(), None);
    daemon.scenario(1, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();

    let reply = owner.drain_for_restart(600).unwrap();
    assert_eq!(
        reply,
        Reply::DrainForRestart { until: at(120) },
        "the lease is capped at 120 seconds"
    );

    {
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
        owner.start_queued().await.unwrap();
    }
    let held = owner.parts.state.find_task(&task(1)).unwrap().member.clone();
    assert_eq!(held.runs().len(), 0, "a queued task starts no run during the drain");
    assert_eq!(held.status(), TaskStatus::Queued);
    assert!(
        events
            .messages()
            .iter()
            .any(|message| message.contains("waits for a restart of the daemon")),
        "the wait is noted: {:?}",
        events.messages()
    );

    daemon.clock.advance(time::Duration::seconds(100));
    let renewed = owner.drain_for_restart(120).unwrap();
    assert_eq!(
        renewed,
        Reply::DrainForRestart { until: at(220) },
        "a new command renews the lease"
    );

    daemon.clock.advance(time::Duration::seconds(120));
    owner.start_queued().await.unwrap();
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.runs().len(),
        1,
        "the queued task starts at the next look once the lease ends"
    );
}

#[tokio::test]
async fn a_drain_holds_a_queued_reviewer_and_a_pool_request() {
    let scripts = tempfile::tempdir().unwrap();
    let bus = bus_with_one_request(scripts.path());
    let daemon = Daemon::new(&reviewed_pair_state(), Some(&bus));
    with_pool_worker(&daemon);
    for n in [1, 2, 3] {
        daemon.scenario(n, "done");
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.drain_for_restart(60).unwrap();

    owner.start_queued().await.unwrap();
    let reviewer = owner.parts.state.find_task(&task(3)).unwrap().member.clone();
    assert_eq!(
        reviewer.runs().len(),
        0,
        "the queued reviewer starts no run during the drain"
    );
    assert_eq!(reviewer.status(), TaskStatus::Queued);

    owner.serve_pool_requests().await.unwrap();
    assert_eq!(
        claims(scripts.path()),
        "",
        "the pool request stays queued during the drain"
    );

    daemon.clock.advance(time::Duration::seconds(60));
    owner.start_queued().await.unwrap();
    assert_eq!(
        owner.parts.state.find_task(&task(3)).unwrap().member.runs().len(),
        1,
        "the queued reviewer starts once the lease ends"
    );
    owner.serve_pool_requests().await.unwrap();
    assert!(
        claims(scripts.path()).contains("claude-pool"),
        "{}",
        claims(scripts.path())
    );
}

#[tokio::test]
async fn a_shorter_renewal_does_not_end_an_active_drain() {
    let daemon = Daemon::new(&solo_queued_state(), None);
    daemon.scenario(1, "done");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.drain_for_restart(120).unwrap();
    let zero = owner.drain_for_restart(0).unwrap();
    assert_eq!(
        zero,
        Reply::DrainForRestart { until: at(120) },
        "a zero lease keeps the lease in force"
    );
    owner.start_queued().await.unwrap();
    let held = owner.parts.state.find_task(&task(1)).unwrap().member.clone();
    assert_eq!(held.runs().len(), 0, "the queued task stays held while the lease lasts");

    daemon.clock.advance(time::Duration::seconds(60));
    let shorter = owner.drain_for_restart(30).unwrap();
    assert_eq!(
        shorter,
        Reply::DrainForRestart { until: at(120) },
        "a shorter renewal keeps the later end"
    );
    owner.start_queued().await.unwrap();
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.runs().len(),
        0,
        "the queued task stays held after a shorter renewal"
    );
}

/// A bus whose queue holds request 1 of `from`, the task of the item's holder, and that writes the arguments of every
/// claim to `claims` beside itself.
fn bus_with_request_from(dir: &Path, from: &TaskId) -> std::path::PathBuf {
    let bus = dir.join("bus");
    let listed = format!(
        r#"[{{"id":1,"from":"claude-2","from_task":"{from}","repo":"team-agents","branch":"main","status":"queued"}}]"#
    );
    std::fs::write(
        &bus,
        format!(
            "#!/bin/sh\n\
             case \"$*\" in\n \
             *inv-list*) printf '[]\\n' ;;\n \
             *helper-list*) printf '%s\\n' '{listed}' ;;\n \
             *helper-next*) echo \"$*\" >> \"$(dirname \"$0\")/claims\" ;;\n \
             *) exit 1 ;;\n\
             esac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    bus
}

/// The blockers the daemon answers to `Command::RestartCheck`, through the `answer` the socket command reaches.
async fn answered_blockers(owner: &super::Owner) -> Vec<RestartBlocker> {
    let Reply::RestartCheck { blockers } = owner.answer(&Command::RestartCheck).await.unwrap() else {
        panic!("the restart check answers with its blockers");
    };
    blockers
}

/// The round of item 1.1 of `team_state`, whose item is in progress with `claude-1`: its holder, task 2, may delegate.
fn assigned_round() -> (State, RoundId) {
    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-w1ai".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let item = "1.1".parse().unwrap();
        team.open_round(round.clone(), Some(item), at(10)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/inv-opus/task-1-1.1".parse().unwrap(),
            },
        )
        .unwrap();
    }
    waiting_for_a_report(&mut state, &[task(1), task(2)]);
    (state, round)
}

/// The round of item 1.1 of `team_state`, approved by `inv-codex`, whose security check runs in the queued checker
/// `task(20)`.
fn approved_round_with_a_queued_checker() -> (State, RoundId) {
    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-w1ai".parse().unwrap();
    state
        .add_reviewer(&team_id(0), member(20, investigator("inv-1")).with_role(Role::Security))
        .unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        let item = "1.1".parse().unwrap();
        let pull = pr(1);
        team.open_round(round.clone(), Some(item), at(10)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "topic".parse().unwrap(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pull.clone(),
                reviews: vec![review("inv-codex", 4)],
            },
        )
        .unwrap();
        team.item_mut(item)
            .unwrap()
            .submit_review(&task(4), ReviewVerdict::Approve, at(21))
            .unwrap();
        let reviews = match team.item(item).unwrap().phase() {
            ItemPhase::InReview { reviews, .. } => reviews.clone(),
            other => panic!("the item is in review after its review, not {other:?}"),
        };
        team.advance_item(item, ItemPhase::Approved { pr: pull, reviews })
            .unwrap();
        team.item_mut(item).unwrap().set_security_check(SecurityCheckState {
            tip: "0123456789012345678901234567890123456789".parse().unwrap(),
            task: Some(task(20)),
            agent: Some("inv-1".parse().unwrap()),
            state: SecurityState::Running,
            fix_passes: None,
        });
    }
    waiting_for_a_report(&mut state, &[task(1), task(2)]);
    (state, round)
}

#[tokio::test]
async fn a_drain_holds_the_queued_pool_request_of_a_round_without_blocking_the_restart() {
    let scripts = tempfile::tempdir().unwrap();
    let (state, round) = assigned_round();
    let bus = bus_with_request_from(scripts.path(), &task(2));
    let daemon = Daemon::new(&state, Some(&bus));
    with_pool_worker(&daemon);
    with_github_account(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = pulls_of(&owner).await;
    owner.observe_open_requests().await.unwrap();
    assert_eq!(
        answered_blockers(&owner).await,
        vec![RestartBlocker::Harness {
            round: round.clone(),
            obligation: Obligation::Worker,
        }],
        "without a drain the open pool request blocks the restart"
    );

    owner.drain_for_restart(120).unwrap();
    owner.serve_pool_requests().await.unwrap();
    assert_eq!(
        claims(scripts.path()),
        "",
        "the pool request stays queued during the drain"
    );

    assert_eq!(
        answered_blockers(&owner).await,
        Vec::<RestartBlocker>::new(),
        "a drain-held pool request blocks no restart"
    );
}

#[tokio::test]
async fn a_drain_holds_the_queued_security_check_of_a_round_without_blocking_the_restart() {
    let (state, round) = approved_round_with_a_queued_checker();
    let daemon = Daemon::new(&state, None);
    with_github_account(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = pulls_of(&owner).await;
    assert_eq!(
        answered_blockers(&owner).await,
        vec![RestartBlocker::Harness {
            round: round.clone(),
            obligation: Obligation::Security,
        }],
        "without a drain the queued security check blocks the restart"
    );

    owner.drain_for_restart(120).unwrap();
    owner.start_queued().await.unwrap();
    let checker = owner.parts.state.find_task(&task(20)).unwrap().member;
    assert_eq!(
        checker.runs().len(),
        0,
        "the queued checker starts no run during the drain"
    );

    assert_eq!(
        answered_blockers(&owner).await,
        Vec::<RestartBlocker>::new(),
        "a drain-held security check blocks no restart"
    );
}

/// A running security checker still blocks a restart during a drain: the drain holds only the queued work.
#[tokio::test]
async fn a_drain_keeps_a_running_security_checker_as_a_blocker() {
    let (mut state, _round) = approved_round_with_a_queued_checker();
    {
        let (_, mut checker) = state.find_task_mut(&task(20)).unwrap();
        checker.transition(TaskStatus::Running).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    with_github_account(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = pulls_of(&owner).await;

    owner.drain_for_restart(120).unwrap();

    assert_eq!(
        answered_blockers(&owner).await,
        vec![RestartBlocker::Run { task: task(20) }],
        "the running checker is a blocker of its own during the drain"
    );
}

/// A pool worker that runs a request still blocks a drained restart: the drain holds only the queued work.
#[tokio::test]
async fn a_drain_keeps_a_running_pool_worker_as_a_blocker() {
    let (state, _round) = assigned_round();
    let daemon = Daemon::new(&state, None);
    with_github_account(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.pulls = pulls_of(&owner).await;
    let worker: AgentName = "claude-pool".parse().unwrap();
    owner.serving.insert(
        task(30),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-1".parse().unwrap(),
            requester_task: task(2),
            worker: worker.clone(),
            started: at(10),
            base: None,
        },
    );

    owner.drain_for_restart(120).unwrap();

    assert_eq!(
        answered_blockers(&owner).await,
        vec![RestartBlocker::PoolWorker {
            worker,
            team: team_id(0),
        }],
        "the running pool worker is a blocker of its own during the drain"
    );
}

/// Moves the tasks to `Waiting`, as a lead or a member waits for a message or a delegation: a queued task of the round
/// would be a queued run of its own, which is not what these tests look at.
fn waiting_for_a_report(state: &mut State, tasks: &[TaskId]) {
    for id in tasks {
        let (_, mut member) = state.find_task_mut(id).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
}

/// Gives the daemon of `daemon` the token of a GitHub account, so that its owner has pull requests: a round waits for
/// its worker or its checker only then.
fn with_github_account(daemon: &Daemon) {
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

/// The pull requests of `owner`'s settings, as the owner of an account has them.
async fn pulls_of(owner: &super::Owner) -> Option<crate::daemon::owner::Pulls> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let autopilot = agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
        .await
        .unwrap();
    let checks = agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
        .await
        .unwrap();
    crate::daemon::owner::Pulls::new(Arc::new(autopilot), Arc::new(checks), &owner.parts.settings).unwrap()
}
