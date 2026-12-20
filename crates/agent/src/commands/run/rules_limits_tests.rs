//! The hand-over advisory of `agent run` reads `[limits]` and `[replacement]` of the team's repository: the rules file
//! of that repository is laid over `agents.toml`, and a repository whose required keys are set only in its rules file
//! is valid.

use std::str::FromStr;

use agent_core::config::AbsolutePath;

use super::*;

/// The roster and tiers every test configuration needs, without any `[repos.*]` table.
const ROSTER: &str = "[agents.claude-1]\ncli = \"claude\"\n[agents.codex-1]\ncli = \"codex\"\n\
     [investigators.inv-0]\ncli = \"codex\"\n[investigators.inv-1]\ncli = \"codex\"\n\
     [investigators.inv-2]\ncli = \"codex\"\n[investigators.inv-3]\ncli = \"codex\"\n\
     [tiers]\nnormal = [\"claude-1\", \"codex-1\"]\n";

/// A home whose `agents.toml` is `config`, with one rules file per `(repository, text)` pair.
fn home_with(config: &str, rules: &[(&str, &str)]) -> (tempfile::TempDir, Home) {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap());
    std::fs::write(home.config_file(), config).unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    for (repo, text) in rules {
        std::fs::write(home.rules_dir().join(format!("{repo}.toml")), text).unwrap();
    }
    (dir, home)
}

#[tokio::test]
async fn the_gate_and_base_branch_of_the_rules_file_make_a_repository_valid() {
    let config = format!("{ROSTER}[limits]\nround_minutes = 60\n[repos.team-agents]\n");
    let rules = "[repo]\ngate = [\"true\"]\nbase_branch = \"main\"\n[limits]\nround_minutes = 30\n";
    let (_dir, home) = home_with(&config, &[("team-agents", rules)]);

    let (limits, _replacement) = local_config_of_repo(&home, &"team-agents".parse().unwrap())
        .await
        .unwrap();

    assert_eq!(
        limits.round_minutes, 30,
        "the rules file of the repository lays its [limits] over agents.toml"
    );
}

#[tokio::test]
async fn the_rules_of_a_second_repository_do_not_change_the_first_one() {
    let config = format!("{ROSTER}[limits]\nround_minutes = 60\n[repos.a]\n[repos.b]\n");
    let rules_a = "[repo]\ngate = [\"true\"]\nbase_branch = \"main\"\n[limits]\nround_minutes = 30\n";
    let rules_b = "[repo]\ngate = [\"true\"]\nbase_branch = \"main\"\n[limits]\nround_minutes = 45\n";
    let (_dir, home) = home_with(&config, &[("a", rules_a), ("b", rules_b)]);

    let (limits_a, _) = local_config_of_repo(&home, &"a".parse().unwrap()).await.unwrap();
    let (limits_b, _) = local_config_of_repo(&home, &"b".parse().unwrap()).await.unwrap();

    assert_eq!(limits_a.round_minutes, 30);
    assert_eq!(limits_b.round_minutes, 45);
}

#[tokio::test]
async fn a_repository_without_rules_file_keeps_the_global_limits() {
    let config =
        format!("{ROSTER}[limits]\nround_minutes = 60\n[repos.a]\ngate = [\"true\"]\nbase_branch = \"main\"\n");
    let (_dir, home) = home_with(&config, &[]);

    let (limits, _) = local_config_of_repo(&home, &"a".parse().unwrap()).await.unwrap();

    assert_eq!(limits.round_minutes, 60);
}
