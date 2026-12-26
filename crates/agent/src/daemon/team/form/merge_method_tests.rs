//! A team snapshots its repository merge method when it is formed.

use std::str::FromStr;

use agent_core::config::{AbsolutePath, Config, MergeMethod};
use agent_core::ids::AgentName;
use agent_core::protocol::AgentList;
use agent_core::state::{MergeMode, TaskListText};
use rand::SeedableRng;
use rand::rngs::Xoshiro256PlusPlus;

use super::*;
use crate::daemon::team::support::{CONFIG, PARALLEL, PLAIN};
use crate::testing::ManualClock;

/// Repository configuration with the requested GitHub merge method.
fn config_with_mode(mode: &str) -> Config {
    Config::from_toml_str(&format!("{CONFIG}merge_method = \"{mode}\"\n")).unwrap()
}

/// Forms a run of `agents` on `list` with the configuration `config`.
fn formed_with(config: &Config, agents: &[&str], list: &str) -> Formed {
    let agents = AgentList::try_from(
        agents
            .iter()
            .map(|name| name.parse::<AgentName>().unwrap())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let request = RunRequest {
        allow_unpushed_base: false,
        repo: "example".parse().unwrap(),
        checkout: AbsolutePath::from_str("/work/example").unwrap(),
        agents,
        task_list: TaskListText::new(list.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    };
    let home = Home::new(&AbsolutePath::from_str("/srv/agents").unwrap());
    let clock = ManualClock::new(crate::fixtures::at(0));
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(11);
    form(&request, config, &home, &clock, &mut rng).unwrap()
}

#[test]
fn a_team_keeps_the_merge_method_it_was_created_with() {
    for (agents, list) in [(vec!["claude-1"], PLAIN), (vec!["claude-1", "claude-2"], PARALLEL)] {
        let original = config_with_mode("squash");
        let formed = formed_with(&original, &agents, list);
        let changed = config_with_mode("merge");
        let later = formed_with(&changed, &agents, list);
        let restored: agent_core::state::Team =
            serde_json::from_str(&serde_json::to_string(&formed.team).unwrap()).unwrap();

        assert_eq!(formed.team.merge_method(), MergeMethod::Squash);
        assert_eq!(restored.merge_method(), MergeMethod::Squash);
        assert_eq!(later.team.merge_method(), MergeMethod::Merge);
    }
}

#[test]
fn a_repository_without_the_key_forms_a_merge_team() {
    let formed = formed_with(&Config::from_toml_str(CONFIG).unwrap(), &["claude-1"], PLAIN);

    assert_eq!(formed.team.merge_method(), MergeMethod::Merge);
}
