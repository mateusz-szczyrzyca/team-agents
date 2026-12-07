//! `[snapshot] keep`: how many numbered snapshots of a task the daemon keeps in a round.

use super::*;

/// The smallest configuration: one normal agent, which is all a task needs.
fn one_agent() -> &'static str {
    "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\nworkers = []\n"
}

/// The configuration of [`one_agent`] with `table` after it.
fn with(table: &str) -> String {
    format!("{}{table}", one_agent())
}

#[test]
fn a_file_without_the_key_keeps_three_snapshots_of_a_task() {
    let config = Config::from_toml_str(one_agent()).unwrap();

    assert_eq!(config.snapshot().keep, 3);
}

#[test]
fn a_snapshot_table_without_the_key_keeps_three_and_leaves_the_warning_size_alone() {
    let config = Config::from_toml_str(&with("\n[snapshot]\nwarn_mb = 50\n")).unwrap();

    assert_eq!((config.snapshot().keep, config.snapshot().warn_mb), (3, 50));
}

#[test]
fn the_key_sets_how_many_snapshots_of_a_task_are_kept() {
    let config = Config::from_toml_str(&with("\n[snapshot]\nkeep = 7\n")).unwrap();

    assert_eq!(config.snapshot().keep, 7);
}

#[test]
fn one_snapshot_is_the_least_that_can_be_kept() {
    let config = Config::from_toml_str(&with("\n[snapshot]\nkeep = 1\n")).unwrap();

    assert_eq!(config.snapshot().keep, 1);
}

#[test]
fn keeping_no_snapshot_is_refused_with_the_reason() {
    let error = Config::from_toml_str(&with("\n[snapshot]\nkeep = 0\n")).unwrap_err();

    assert!(matches!(error, ConfigError::SnapshotKeepZero));
    assert!(error.to_string().contains("briefing"), "the words say why: {error}");
}

#[test]
fn a_negative_or_fractional_number_is_not_a_count() {
    for text in ["\n[snapshot]\nkeep = -1\n", "\n[snapshot]\nkeep = 1.5\n"] {
        let error = Config::from_toml_str(&with(text)).unwrap_err();

        assert!(matches!(error, ConfigError::Parse(_)), "{text}: {error}");
    }
}
