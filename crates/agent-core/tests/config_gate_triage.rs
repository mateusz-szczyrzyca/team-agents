//! `gate_triage` under `[workers]`, through the public API: whether a failed gate is given to a worker to read.

#[cfg(test)]
mod config_gate_triage {
    use agent_core::config::Config;

    /// A configuration with one agent, followed by `extra`.
    fn config_with(extra: &str) -> String {
        format!("[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n{extra}")
    }

    // Rule: a configuration without the key keeps today's behaviour: the gate is not given to a worker.
    #[test]
    fn gate_triage_is_off_by_default() {
        let config = Config::from_toml_str(&config_with("")).unwrap_or_else(|error| panic!("{error:?}"));
        assert!(!config.workers().gate_triage());
        let config = Config::from_toml_str(&config_with("[workers]\ntries = 1\n"))
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert!(!config.workers().gate_triage());
    }

    // Rule: the key is read from the `[workers]` table as given.
    #[test]
    fn gate_triage_is_read_from_the_workers_table() {
        let config = Config::from_toml_str(&config_with("[workers]\ngate_triage = true\n"))
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert!(config.workers().gate_triage());
    }

    // Rule: the example configuration names the key.
    #[test]
    fn the_example_config_names_gate_triage() {
        let example = include_str!("../../../config/agents.example.toml");
        assert!(example.contains("gate_triage"), "the example has no `gate_triage` line");
    }
}
