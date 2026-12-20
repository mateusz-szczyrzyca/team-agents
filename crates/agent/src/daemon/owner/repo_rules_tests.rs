//! Two repositories in one configuration, the rules file of `team-agents` only: the decisions of a task or team of
//! `team-agents` read its rules, and the same decisions for `other` keep the global configuration. Each test checks
//! the repository of the task it asks about, so a lookup that falls back to the global configuration is seen.

use agent_core::config::RepoName;
use agent_core::decide::replacement::ReplacementMode;
use agent_core::state::{Crew, Member, MergeMode, State, TaskListText, Team};

use super::fixture::{Daemon, n};
use crate::fixtures::{at, normal, solo_state, task, team_id};

/// The repository of the second team, which has no rules file.
fn other() -> RepoName {
    "other".parse().unwrap()
}

/// Two solo teams: `team-agents` with task 1 (`claude-1`) and `other` with task 5 (`claude-2`).
pub(super) fn two_repo_state() -> State {
    let mut state = solo_state();
    let crew = Crew::solo(Member::new(task(5), normal("claude-2"))).unwrap();
    state
        .insert_team(Team::new(
            team_id(1),
            other(),
            at(0),
            MergeMode::NoMerge,
            TaskListText::new("Solo task.\n".to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    state
}

/// A daemon of [`two_repo_state`] whose configuration has a section for `other`, and whose rules file for
/// `team-agents` holds `rules`.
fn two_repos(rules: &str) -> Daemon {
    two_repos_with_bus(rules, None)
}

/// [`two_repos`] with the bus program `program` (none: the bus is not called).
pub(super) fn two_repos_with_bus(rules: &str, program: Option<&std::path::Path>) -> Daemon {
    let daemon = Daemon::new(&two_repo_state(), program);
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    daemon.rules(rules);
    daemon
}

// Rule: `[replacement] mode = "off"` in the rules of `team-agents` is the mode of its task; the task of `other` keeps
// the global mode.
#[tokio::test]
async fn the_replacement_mode_of_a_task_is_the_one_of_its_repository() {
    let daemon = two_repos("[replacement]\nmode = \"off\"\n");
    let (owner, _sinks) = daemon.bare_owner().await;
    let global = owner.parts.settings.config.replacement().mode();

    assert_ne!(
        global,
        ReplacementMode::Off,
        "the global configuration keeps the ladder"
    );
    assert_eq!(
        owner.replacement_of_task(&task(1)).unwrap().mode(),
        ReplacementMode::Off
    );
    assert_eq!(owner.replacement_of_task(&task(5)).unwrap().mode(), global);
}

// Rule: `[workers]` of `team-agents` is the worker settings of its team; the team of `other` keeps the global ones
// in every key the owner reads: the tries, the seconds, the steps per task and the gate triage.
#[tokio::test]
async fn the_worker_settings_of_a_team_are_the_ones_of_its_repository() {
    let daemon = two_repos("[workers]\ntries = 3\nseconds = 120\nsteps_per_task = 4\ngate_triage = false\n");
    let (owner, _sinks) = daemon.bare_owner().await;
    let global = owner.parts.settings.config.workers().clone();

    let ours = owner.worker_settings_of(&team_id(0));
    assert_eq!(
        (ours.tries(), ours.seconds(), ours.steps_per_task(), ours.gate_triage()),
        (3, 120, 4, false)
    );
    let theirs = owner.worker_settings_of(&team_id(1));
    assert_eq!(
        (
            theirs.tries(),
            theirs.seconds(),
            theirs.steps_per_task(),
            theirs.gate_triage()
        ),
        (
            global.tries(),
            global.seconds(),
            global.steps_per_task(),
            global.gate_triage()
        )
    );
}

// Rule: `[plan] bounces = 1` in the rules of `team-agents` sends back a run whose questions file cannot be read, so
// its task is queued again; the task of `other` keeps the global `bounces = 0` and fails.
#[tokio::test]
async fn unusable_questions_are_sent_back_by_the_bounces_of_their_repository() {
    use crate::daemon::notice::Notice;
    use agent_core::status::TaskStatus;

    let daemon = two_repos("[plan]\nbounces = 1\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let global = owner.parts.settings.config.plan().bounces();
    assert_eq!(global, 0, "the global configuration allows no send-back");
    for (task_id, expected) in [(task(1), TaskStatus::Queued), (task(5), TaskStatus::Failed)] {
        std::fs::create_dir_all(daemon.home.records_dir(&task_id)).unwrap();
        std::fs::create_dir_all(daemon.home.task_dir(&task_id)).unwrap();
        let notice = Notice::QuestionsMissing {
            file: daemon.run_questions_file(1, 1),
            reason: "missing run question".to_owned(),
        };

        let (status, _) = owner
            .unusable_questions(&task_id, n(1), "missing run question".to_owned(), notice)
            .unwrap();

        assert_eq!(status, expected, "task {task_id:?}");
    }
}

/// The two-repository state of [`two_repo_state`] where the member of each task has run once and stopped at its turn
/// limit in session `ses-1`, so that a renewal of its session is possible.
fn two_repo_runs_state() -> State {
    use agent_core::state::RunEnd;
    use agent_core::status::TaskStatus;

    let mut state = two_repo_state();
    for number in [1, 5] {
        let mut member = state.find_task_mut(&task(number)).unwrap().1;
        member.transition(TaskStatus::Running).unwrap();
        member
            .begin_run(crate::fixtures::run(1), at(10), Some("ses-1".parse().unwrap()))
            .unwrap();
        member.end_run(at(15), RunEnd::TurnLimit).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    state
}

// Rule: `[replacement] new_sessions = 0` in the rules of `team-agents` gives no new session to its task, so the ladder
// after a failed run does not renew the member; the task of `other` keeps the global budget and is renewed.
#[tokio::test]
async fn the_new_sessions_of_the_rules_file_are_the_budget_of_its_repository() {
    use agent_core::decide::ladder::Trouble;
    use agent_core::kinds::Role;

    let daemon = Daemon::new(&two_repo_runs_state(), None);
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    daemon.rules("[replacement]\nnew_sessions = 0\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let global = owner.parts.settings.config.replacement().new_sessions().get();
    assert!(global > 0, "the global configuration allows a new session");

    let ours = owner.climb(&task(1), Role::Solo, Trouble::Failed, 1).unwrap();
    let theirs = owner.climb(&task(5), Role::Solo, Trouble::Failed, 1).unwrap();

    assert_ne!(
        ours,
        super::Step::NewSession,
        "the rules of the repository allow no new session"
    );
    assert_eq!(theirs, super::Step::NewSession);
}
