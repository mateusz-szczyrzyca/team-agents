//! Worker quality settings through the configuration boundary.

use agent_core::config::{Config, ConfigError};

fn configuration(extra: &str) -> String {
    format!("[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n{extra}")
}

#[test]
fn judgement_defaults() {
    for extra in ["", "[workers]\n"] {
        let config = Config::from_toml_str(&configuration(extra)).unwrap();
        assert_eq!(
            (config.workers().judge_last(), config.workers().poor_percent()),
            (10, 50)
        );
    }
}

#[test]
fn judgement_keys_are_read() {
    for (last, percent) in [(0, 1), (12, 75), (u32::MAX, 100)] {
        let text = configuration(&format!("[workers]\njudge_last = {last}\npoor_percent = {percent}\n"));
        let result = Config::from_toml_str(&text);
        assert!(
            matches!(&result, Ok(config) if (config.workers().judge_last(), config.workers().poor_percent()) == (last, percent)),
            "{result:?}"
        );
    }
}

#[test]
fn poor_percent_out_of_bounds_is_refused() {
    for value in [0, 101] {
        let result = Config::from_toml_str(&configuration(&format!("[workers]\npoor_percent = {value}\n")));
        assert!(matches!(result, Err(ConfigError::WorkersPoorPercent { value: refused }) if refused == value));
    }
}

#[test]
fn the_example_config_names_the_keys() {
    let example = include_str!("../../../config/agents.example.toml");
    assert!(example.contains("# judge_last = 10"));
    assert!(example.contains("# poor_percent = 50"));
}
