//! The publication mode a new team takes from its repository's `publication` key.

use std::str::FromStr;

use agent_core::config::{AbsolutePath, Config, PublicationMode};
use agent_core::ids::AgentName;
use agent_core::protocol::AgentList;
use agent_core::state::{MergeMode, TaskListText};
use rand::SeedableRng;
use rand::rngs::Xoshiro256PlusPlus;

use super::*;
use crate::daemon::team::support::{CONFIG, PARALLEL, PLAIN};
use crate::testing::ManualClock;

/// [`CONFIG`] with the key `publication` set to `mode` for its repository `example`.
fn config_with_mode(mode: &str) -> Config {
    Config::from_toml_str(&format!("{CONFIG}publication = \"{mode}\"\n")).unwrap()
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

// Rule: a repository that sets `publication = "per-item"` gives its teams one pull request per item.
#[test]
fn a_per_item_repository_forms_a_per_item_team() {
    let formed = formed_with(&config_with_mode("per-item"), &["claude-1", "claude-2"], PARALLEL);

    assert_eq!(formed.team.publication(), PublicationMode::PerItem);
}

// Rule: a solo task of such a repository carries the same mode in its team.
#[test]
fn a_solo_task_of_a_per_item_repository_carries_the_mode() {
    let formed = formed_with(&config_with_mode("per-item"), &["claude-1"], PLAIN);

    assert_eq!(formed.team.publication(), PublicationMode::PerItem);
}

// Rule: a repository without the key forms integration teams, as before.
#[test]
fn a_repository_without_the_key_forms_an_integration_team() {
    let config = Config::from_toml_str(CONFIG).unwrap();

    let formed = formed_with(&config, &["claude-1", "claude-2"], PARALLEL);

    assert_eq!(formed.team.publication(), PublicationMode::Integration);
}
