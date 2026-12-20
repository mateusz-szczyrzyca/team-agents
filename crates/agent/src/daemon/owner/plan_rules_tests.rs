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
