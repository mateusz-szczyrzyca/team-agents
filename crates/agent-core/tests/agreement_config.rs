//! The `[supervision]` agreement configuration through the public API: the kind of agreement the supervisors
//! reach before a change runs, the objection window and the lead time.
use agent_core::config::{Agreement, Config, ConfigError, InvalidAgreement, InvalidSupervision, SupervisionKey};

/// Agreement texts the configuration must refuse: empty, a typo, case differences and non-ASCII.
const INVALID_AGREEMENTS: [&str; 5] = ["", "consensus", "Lead", "MAJORITY", "consensüs"];

/// The agreements, each with the text that names it.
const AGREEMENTS: [(&str, Agreement); 3] = [
    ("lead", Agreement::Lead),
    ("consensus_or_human", Agreement::ConsensusOrHuman),
    ("majority", Agreement::Majority),
];

/// A minimal valid configuration with the supervision `table` appended.
fn config(table: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(&format!(
        "[agents.agent-a]\ncli = \"codex\"\n[tiers]\nnormal = [\"agent-a\"]\nworkers = []\n{table}"
    ))
}

#[test]
fn the_agreement_keys_have_their_defaults() {
    for table in ["", "[supervision]"] {
        let settings = *config(table).unwrap().supervision();
        assert_eq!(
            (
                settings.agreement(),
                settings.objection_minutes(),
                settings.lead_hours()
            ),
            (Agreement::Lead, 15, 24)
        );
    }
}

#[test]
fn each_agreement_is_read_from_the_file() {
    for (text, expected) in AGREEMENTS {
        let settings = *config(&format!("[supervision]\nagreement = {text:?}"))
            .unwrap()
            .supervision();
        assert_eq!(settings.agreement(), expected);
    }
}

#[test]
fn objection_and_lead_hours_are_read_within_their_bounds() {
    for (key, values) in [("objection_minutes", [1, 15, 240]), ("lead_hours", [1, 24, 168])] {
        for value in values {
            let settings = *config(&format!("[supervision]\n{key} = {value}"))
                .unwrap()
                .supervision();
            let actual = match key {
                "objection_minutes" => settings.objection_minutes(),
                "lead_hours" => settings.lead_hours(),
                _ => panic!("table key"),
            };
            assert_eq!(i64::from(actual), value, "{key}");
        }
    }
}

#[test]
fn an_objection_time_outside_its_bounds_is_refused() {
    for value in [-1, 0, 241, i64::MAX] {
        let err = config(&format!("[supervision]\nobjection_minutes = {value}")).expect_err("outside the bound");
        assert!(
            matches!(err, ConfigError::Supervision(InvalidSupervision { key: SupervisionKey::ObjectionMinutes, value: actual_value, .. }) if actual_value == value)
        );
    }
    assert_eq!(SupervisionKey::ObjectionMinutes.to_string(), "objection_minutes");
}

#[test]
fn a_lead_hours_time_outside_its_bounds_is_refused() {
    for value in [-1, 0, 169, i64::MAX] {
        let err = config(&format!("[supervision]\nlead_hours = {value}")).expect_err("outside the bound");
        assert!(
            matches!(err, ConfigError::Supervision(InvalidSupervision { key: SupervisionKey::LeadHours, value: actual_value, .. }) if actual_value == value)
        );
    }
    assert_eq!(SupervisionKey::LeadHours.to_string(), "lead_hours");
}

#[test]
fn an_unknown_agreement_is_refused() {
    for text in INVALID_AGREEMENTS {
        let err = config(&format!("[supervision]\nagreement = {text:?}")).expect_err("not a valid agreement");
        assert!(matches!(err, ConfigError::SupervisionAgreement(InvalidAgreement { text: actual }) if actual == text));
    }
}

#[test]
fn direct_parsing_rejects_invalid_agreement_texts() {
    for text in INVALID_AGREEMENTS {
        let err = text.parse::<Agreement>().unwrap_err();
        assert!(matches!(err, InvalidAgreement { .. }));
    }
}

#[test]
fn valid_agreements_round_trip_their_display_forms() {
    for (text, expected) in AGREEMENTS {
        let parsed: Agreement = text.parse().unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.to_string(), text);
    }
}

#[test]
fn valid_agreements_round_trip_their_serde_forms() {
    for (text, expected) in AGREEMENTS {
        let raw = format!("\"{text}\"");
        assert_eq!(serde_json::to_string(&expected).unwrap(), raw);
        assert_eq!(serde_json::from_str::<Agreement>(&raw).unwrap(), expected);
    }
}
