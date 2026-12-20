//! The rules file of a repository drives the plan of its tasks: `[plan] bounces` of `rules/team-agents.toml` is read
//! for a task on that repository, not the value of `agents.toml`.

use agent_core::state::PlanStage;
use agent_core::status::TaskStatus;

use super::fixture::{Daemon, n};
use crate::fixtures::{solo_state, task};

/// A daemon of `solo_state()` whose global configuration holds runs to their plan one time, and whose rules file for
/// the repository holds `rules`.
fn with_bounces_and_rules(rules: &str) -> Daemon {
    let daemon = Daemon::new(&solo_state(), None);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", "[plan]\nbounces = 1\n"),
    )
    .unwrap();
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(daemon.home.rules_dir().join("team-agents.toml"), rules).unwrap();
    daemon
}

/// A plan that does not parse: every run of it is judged and sent back.
const NOT_A_PLAN: &str = "1. Work\nnot a step — zażółć\n";

// Rule: with `[plan] bounces = 3` in the repository's rules file the run is sent back the fourth time before the
// human is asked, although agents.toml only allows one send-back.
#[tokio::test]
async fn the_bounces_of_the_rules_file_send_back_more_often() {
    let mut daemon = with_bounces_and_rules("[plan]\nbounces = 3\n");
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), NOT_A_PLAN).unwrap();
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 4, "the rules file allows three send-backs");
    let keeping = member.plan().unwrap();
    assert_eq!(keeping.spent(), 3);
    assert_eq!(
        keeping.stage(),
        PlanStage::Asked { question: n(1) },
        "after the third send-back the human is asked"
    );
}

// Rule: a repository without rules keeps the global behaviour: the second bad run asks the human.
#[tokio::test]
async fn without_rules_one_bounce_asks_the_human_after_two_runs() {
    let mut daemon = with_bounces_and_rules("");
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), NOT_A_PLAN).unwrap();
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 2, "agents.toml alone allows one send-back");
}

/// The judgement of step `1.1` of task 1, as the history holds it.
fn judgement_of_step(daemon: &Daemon) -> agent_runtime::history::JudgementRecord {
    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    reader
        .latest_judgements(&task(1))
        .unwrap()
        .get(&"1.1".parse().unwrap())
        .cloned()
        .expect("a judgement of the step")
}

/// A daemon of `solo_state()` whose run of task 1 writes a plan with one command check, and whose rules file `file`
/// holds `rules`; the repository of task 1 is `team-agents`.
fn command_check_daemon(file: &str, rules: &str) -> Daemon {
    let daemon = Daemon::new(&solo_state(), None);
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(daemon.home.rules_dir().join(file), rules).unwrap();
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .unwrap();
    daemon
}

// Rule: `[plan] check_seconds = 0` in the rules file of the repository declares the command check of its plan instead of
// running it; the global configuration runs it.
#[tokio::test]
async fn the_check_seconds_of_the_rules_file_declare_a_command_check() {
    let mut daemon = command_check_daemon("team-agents.toml", "[plan]\ncheck_seconds = 0\n");
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of_step(&daemon).state,
        agent_core::plan::judge::JudgementState::Declared
    );
}

// Rule: `[plan] check_refuse = ["/bin/sh"]` in the rules file of the repository refuses the command check, which the
// global configuration would run.
#[tokio::test]
async fn the_check_refuse_of_the_rules_file_refuses_a_command_check() {
    let mut daemon = command_check_daemon("team-agents.toml", "[plan]\ncheck_refuse = [\"/bin/sh\"]\n");
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of_step(&daemon).reason.as_deref(),
        Some("refused gate command")
    );
}

// Rule: `[plan] check_seconds = 0` in the rules file of another repository leaves the command check of `team-agents`
// to the global configuration, which runs it.
#[tokio::test]
async fn the_check_seconds_of_another_repositorys_rules_file_run_the_check() {
    let mut daemon = command_check_daemon("other.toml", "[plan]\ncheck_seconds = 0\n");
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of_step(&daemon).state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}
