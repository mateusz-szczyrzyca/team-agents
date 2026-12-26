//! Selection leaves every unrelated run on the existing profile.
use super::*;
#[test]
fn a_codex_split_investigation_under_strict_gets_the_reader_profile() {
    let split = InvestigationKind::Split {
        item: "1.1".parse().unwrap(),
    };
    assert_eq!(
        SandboxProfile::select(SecurityLevel::Strict, CliKind::Codex, Some(&split)),
        SandboxProfile::Reader
    );
}
#[test]
fn a_coordinator_and_a_conflict_investigation_under_strict_keep_todays_rules() {
    let conflict = InvestigationKind::Conflict {
        item: "1.1".parse().unwrap(),
    };
    for kind in [
        None,
        Some(&conflict),
        Some(&InvestigationKind::Question),
        Some(&InvestigationKind::Review),
        Some(&InvestigationKind::Unknown("future".to_owned())),
    ] {
        assert_eq!(
            SandboxProfile::select(SecurityLevel::Strict, CliKind::Codex, kind),
            SandboxProfile::Standard
        );
    }
}
#[test]
fn normal_never_selects_a_reader_and_unsupported_clis_remain_standard() {
    let split = InvestigationKind::Split {
        item: "1.1".parse().unwrap(),
    };
    for cli in [CliKind::Codex, CliKind::Claude, CliKind::Gemini, CliKind::Opencode] {
        assert_eq!(
            SandboxProfile::select(SecurityLevel::Normal, cli, Some(&split)),
            SandboxProfile::Standard
        );
    }
    for cli in [CliKind::Claude, CliKind::Gemini, CliKind::Opencode] {
        assert_eq!(
            SandboxProfile::select(SecurityLevel::Strict, cli, Some(&split)),
            SandboxProfile::Standard
        );
    }
}
