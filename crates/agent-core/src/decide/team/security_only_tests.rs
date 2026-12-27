//! A `security_only` investigator takes no place in a team and does not count among the reviewers a team leaves
//! outside it.

use rand::SeedableRng;
use rand::rngs::Xoshiro256PlusPlus;

use super::{TeamPlan, TeamPlanError, TeamRequest, needs_review_rotation_warning, plan_team};
use crate::config::Config;
use crate::ids::AgentName;
use crate::protocol::AgentList;

/// A normal agent, two general investigators and the security-only `inv-guard`.
const CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"
[investigators.inv-a]
cli = "claude"
[investigators.inv-b]
cli = "codex"
[investigators.inv-guard]
cli = "claude"
security_only = true
[tiers]
normal = ["claude-1"]
"#;

/// The plan `agent run` would make for `agents` with no coordinator named.
fn plan(text: &str, agents: &[&str]) -> Result<TeamPlan, TeamPlanError> {
    let config = Config::from_toml_str(text).unwrap();
    let names: Vec<AgentName> = agents.iter().map(|name| name.parse().unwrap()).collect();
    let agents = AgentList::try_from(names).unwrap();
    let request = TeamRequest {
        agents: &agents,
        flag_coordinator: None,
        listed_coordinator: None,
    };
    plan_team(&request, &config, &mut Xoshiro256PlusPlus::seed_from_u64(7))
}

#[test]
fn a_security_only_investigator_does_not_count_among_the_reviewers_outside_a_team() {
    let error = plan(CONFIG, &["claude-1", "inv-a"]).unwrap_err();

    assert_eq!(
        error,
        TeamPlanError::TooManyInvestigators {
            in_team: 1,
            configured: 2,
            required: 2,
        }
    );
}

#[test]
fn a_security_only_investigator_cannot_work_alone_or_in_a_team() {
    for agents in [&["inv-guard"][..], &["claude-1", "inv-guard"][..]] {
        let error = plan(CONFIG, agents).unwrap_err();

        assert_eq!(
            error,
            TeamPlanError::SecurityOnlyInvestigator {
                name: "inv-guard".parse().unwrap()
            },
            "{agents:?}"
        );
    }
}

#[test]
fn the_rotation_warning_does_not_count_a_security_only_investigator() {
    let text = format!("{CONFIG}\n[investigators.inv-c]\ncli = \"gemini\"\n");
    let config = Config::from_toml_str(&text).unwrap();
    let agents = AgentList::try_from(vec!["claude-1".parse::<AgentName>().unwrap()]).unwrap();

    assert!(needs_review_rotation_warning(&config, &agents));
}
