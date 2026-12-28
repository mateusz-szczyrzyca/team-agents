//! Defaults and inclusive bounds of the supervision configuration.
use super::*;
use crate::config::{Config, ConfigError};

fn config(table: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(&format!(
        "[agents.agent-a]\ncli = \"codex\"\n[tiers]\nnormal = [\"agent-a\"]\nworkers = []\n{table}"
    ))
}

#[test]
fn the_room_keys_are_read_and_bounded() {
    for table in [
        "",
        "[supervision]",
        "[supervision]\nturn_minutes = 10",
        "[supervision]\nposts_per_hour = 6",
        "[supervision]\nroom_keep = 200",
    ] {
        let settings = *config(table).unwrap().supervision();
        assert_eq!(
            (settings.turn_minutes(), settings.posts_per_hour(), settings.room_keep()),
            (10, 6, 200)
        );
    }
    for (key, values) in [
        ("turn_minutes", [1, 60]),
        ("posts_per_hour", [1, 60]),
        ("room_keep", [20, 2000]),
    ] {
        for value in values {
            let settings = *config(&format!("[supervision]\n{key} = {value}"))
                .unwrap()
                .supervision();
            let actual = match key {
                "turn_minutes" => settings.turn_minutes(),
                "posts_per_hour" => settings.posts_per_hour(),
                "room_keep" => settings.room_keep(),
                _ => panic!("table key"),
            };
            assert_eq!(i64::from(actual), value, "{key}");
        }
    }
}

#[test]
fn each_out_of_bounds_value_identifies_the_key_and_value() {
    for (key, name, values) in [
        (SupervisionKey::TurnMinutes, "turn_minutes", [0, 61, -1, i64::MAX]),
        (SupervisionKey::PostsPerHour, "posts_per_hour", [0, 61, -1, i64::MAX]),
        (SupervisionKey::RoomKeep, "room_keep", [19, 2001, -1, i64::MAX]),
    ] {
        for value in values {
            let err = config(&format!("[supervision]\n{name} = {value}")).expect_err("outside the bound");
            assert!(
                matches!(err, ConfigError::Supervision(InvalidSupervision { key: actual_key, value: actual_value, .. }) if actual_key == key && actual_value == value)
            );
        }
        assert_eq!(key.to_string(), name);
    }
}

#[test]
fn unknown_supervision_key_and_non_numeric_value_are_rejected() {
    for table in ["[supervision]\nunknown = 1", "[supervision]\nturn_minutes = \"ten\""] {
        assert!(matches!(config(table), Err(ConfigError::Parse(_))));
    }
}
