//! Independent outside-call retention configuration.
use super::*;

#[test]
fn calls_cutoff_uses_its_own_keep_days_when_other_retention_is_disabled() {
    let config =
        Config::from_toml_str("[log]\ncalls_keep_days = 14\nkeep_days = 0\n[history]\nkeep_days = 0\n").unwrap();
    let now = "2026-11-30T00:00:00Z".parse().unwrap();
    assert_eq!(
        calls_cutoff(&config, now),
        Some("2026-11-16T00:00:00Z".parse().unwrap())
    );
}
