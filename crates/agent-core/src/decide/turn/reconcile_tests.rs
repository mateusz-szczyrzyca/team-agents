use super::*;
use crate::config::Config;
use crate::state::{RoomId, Timestamp};
use std::fmt::Write;

/// Creates a test configuration with zeta, alpha, and middle supervisors.
fn config() -> Config {
    Config::from_toml_str(
        "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n\
         [supervisors.zeta]\ncli = 'codex'\n[supervisors.alpha]\ncli = 'claude'\n\
         [supervisors.middle]\ncli = 'codex'\n",
    )
    .unwrap()
}

/// Creates a turn with zeta as current supervisor and alpha, middle as remaining.
fn zeta_alpha_middle_turn(first: RoomId) -> Turn {
    let config = config();
    Turn::open(&config, first, None).unwrap()
}

/// Creates a configuration using `Config::from_toml_str` with full sandbox and `require_token` enabled.
fn full_sandbox_require_token_config(supervisors: &[(&str, &str)]) -> Config {
    let mut toml_string = String::from("[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n");
    for (name, cli) in supervisors {
        match write!(toml_string, "[supervisors.{name}]\ncli = '{cli}'\n") {
            Ok(()) => {}
            Err(e) => panic!("failed to write to string: {e}"),
        }
    }
    Config::from_toml_str(&toml_string).unwrap()
}

#[test]
fn removing_queued_current_supervisor_promotes_alpha_in_queued_phase() {
    // Arrange
    let _config = config();
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = zeta_alpha_middle_turn(first.clone());
    turn.join(latest.clone()); // Turn now has first=M-1, latest=M-5, current=zeta, remaining=[alpha, middle]

    // Create config without zeta (removing the queued current supervisor)
    let new_config = full_sandbox_require_token_config(&[("alpha", "claude"), ("middle", "codex")]);
    let (result, removed) = turn.reconcile_configured(&new_config);
    assert_eq!(removed, vec!["zeta".parse().unwrap()]);
    assert!(result.is_some());
    let result_turn = result.unwrap();
    assert_eq!(*result_turn.current(), "alpha".parse().unwrap());
    assert_eq!(result_turn.phase(), Phase::Queued);
    assert_eq!(*result_turn.first(), first);
    assert_eq!(*result_turn.latest(), latest);
}

#[test]
fn removing_running_current_supervisor_promotes_alpha_in_queued_phase() {
    // Arrange
    let _config = config();
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = zeta_alpha_middle_turn(first.clone());
    turn.join(latest.clone()); // Turn now has first=M-1, latest=M-5, current=zeta, remaining=[alpha, middle]
    let started_at: Timestamp = "2026-12-28T12:00:00Z".parse().unwrap();
    let running_turn = turn.started(started_at); // Now it's running

    // Create config without zeta (removing the running current supervisor)
    let new_config = full_sandbox_require_token_config(&[("alpha", "claude"), ("middle", "codex")]);
    let (result, removed) = running_turn.reconcile_configured(&new_config);
    assert_eq!(removed, vec!["zeta".parse().unwrap()]);
    assert!(result.is_some());
    let result_turn = result.unwrap();
    assert_eq!(*result_turn.current(), "alpha".parse().unwrap());
    assert_eq!(result_turn.phase(), Phase::Queued); // Should be promoted to queued
    assert_eq!(*result_turn.first(), first);
    assert_eq!(*result_turn.latest(), latest);
}

#[test]
fn removing_only_alpha_preserves_zeta_and_its_running_start_and_leaves_middle_next() {
    // Arrange
    let _config = config();
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = zeta_alpha_middle_turn(first.clone());
    turn.join(latest.clone()); // Turn now has first=M-1, latest=M-5, current=zeta, remaining=[alpha, middle]
    let started_at: Timestamp = "2026-12-28T12:00:00Z".parse().unwrap();
    let running_turn = turn.started(started_at); // Now it's running with zeta

    // Create config without alpha (removing only alpha)
    let new_config = full_sandbox_require_token_config(&[("zeta", "codex"), ("middle", "codex")]);
    let (result, removed) = running_turn.reconcile_configured(&new_config);
    assert_eq!(removed, vec!["alpha".parse().unwrap()]);
    assert!(result.is_some());
    let result_turn = result.unwrap();
    assert_eq!(*result_turn.current(), "zeta".parse().unwrap()); // Zeta should remain current
    assert_eq!(result_turn.phase(), Phase::Running { started: started_at }); // Running start preserved
    assert_eq!(*result_turn.first(), first);
    assert_eq!(*result_turn.latest(), latest);
    // Middle should be next (after zeta in remaining)
    assert_eq!(
        result_turn.remaining.front().unwrap(),
        &"middle".parse::<SupervisorName>().unwrap()
    );
}

#[test]
fn removing_all_supervisors_closes_the_turn_and_reports_zeta_alpha_middle_in_original_order() {
    // Arrange
    let _config = config();
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = zeta_alpha_middle_turn(first.clone());
    turn.join(latest.clone()); // Turn now has first=M-1, latest=M-5, current=zeta, remaining=[alpha, middle]

    // Create config with no supervisors (removing all supervisors)
    let new_config = full_sandbox_require_token_config(&[]);
    let (result, removed) = turn.reconcile_configured(&new_config);
    // Should report all supervisors in original order: zeta, alpha, middle
    assert_eq!(
        removed,
        vec![
            "zeta".parse().unwrap(),
            "alpha".parse().unwrap(),
            "middle".parse().unwrap()
        ]
    );

    assert!(result.is_none()); // Turn should be closed
}

#[test]
fn unchanged_config_preserves_the_complete_turn_and_reports_no_removals() {
    // Arrange
    let config = config();
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = zeta_alpha_middle_turn(first.clone());
    turn.join(latest.clone()); // Turn now has first=M-1, latest=M-5, current=zeta, remaining=[alpha, middle]

    let started_at: Timestamp = "2026-12-28T12:00:00Z".parse().unwrap();
    let running_turn = turn.started(started_at); // Now it's running

    // Act
    let (result, removed) = running_turn.reconcile_configured(&config);

    // Assert
    assert_eq!(removed, Vec::<SupervisorName>::new()); // No removals
    assert!(result.is_some()); // Turn preserved
    let result_turn = result.unwrap();
    assert_eq!(*result_turn.current(), "zeta".parse().unwrap());
    assert_eq!(result_turn.phase(), Phase::Running { started: started_at });
    assert_eq!(*result_turn.first(), first);
    assert_eq!(*result_turn.latest(), latest);
    // Remaining should be unchanged: [alpha, middle]
    assert_eq!(
        *result_turn.remaining.front().unwrap(),
        "alpha".parse::<SupervisorName>().unwrap()
    );
    assert_eq!(
        *result_turn.remaining.get(1).unwrap(),
        "middle".parse::<SupervisorName>().unwrap()
    );
}

#[test]
fn verifies_first_m_1_and_latest_m_5_where_a_turn_remains() {
    // Arrange
    let _config = config();
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = zeta_alpha_middle_turn(first.clone());
    turn.join(latest.clone()); // Turn now has first=M-1, latest=M-5, current=zeta, remaining=[alpha, middle]

    // Create config without zeta (removing the queued current supervisor)
    let new_config = full_sandbox_require_token_config(&[("alpha", "claude"), ("middle", "codex")]);

    // Act
    let (result, removed) = turn.reconcile_configured(&new_config);

    // Assert
    assert_eq!(removed, vec!["zeta".parse().unwrap()]);
    assert!(result.is_some());
    let result_turn = result.unwrap();
    // Verify first is still M-1
    assert_eq!(*result_turn.first(), first);
    // Verify latest is still M-5
    assert_eq!(*result_turn.latest(), latest);
    // Verify current is now alpha (promoted)
    assert_eq!(*result_turn.current(), "alpha".parse().unwrap());
    // Verify phase is Queued
    assert_eq!(result_turn.phase(), Phase::Queued);
}
