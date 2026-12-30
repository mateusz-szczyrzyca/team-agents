//! Tests for security check decisions.

use std::num::NonZeroU32;

use crate::config::SecurityCheck;
use crate::decide::security::{SecurityStep, next};
use crate::state::{CommitId, SecurityCheckState, SecurityState};

/// A commit ID for tests.
fn commit_id() -> CommitId {
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap()
}

/// Another commit ID for tests.
fn other_commit_id() -> CommitId {
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".parse().unwrap()
}

#[test]
fn off_is_never_asked() {
    let check = SecurityCheck::Off;
    let touches_paths = true;
    let item_tip = commit_id();
    let current = None;

    let step = next(check, touches_paths, &item_tip, current);

    assert_eq!(step, SecurityStep::NotAsked);
}

#[test]
fn paths_mode_skips_an_untouched_diff() {
    let check = SecurityCheck::Paths;
    let touches_paths = false;
    let item_tip = commit_id();
    let current = None;

    let step = next(check, touches_paths, &item_tip, current);

    assert_eq!(step, SecurityStep::Skip);

    // Test same tip Skipped Merge
    let current = SecurityCheckState {
        tip: item_tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Skipped,
        fix_passes: None,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Merge);
}

#[test]
fn no_state_starts_a_check() {
    let check = SecurityCheck::Always;
    let touches_paths = false; // doesn't matter for Always
    let item_tip = commit_id();
    let current = None;

    let step = next(check, touches_paths, &item_tip, current);

    assert_eq!(step, SecurityStep::Start);
}

#[test]
fn a_state_of_another_tip_starts_a_new_check() {
    let check = SecurityCheck::Always;
    let touches_paths = false; // doesn't matter for Always
    let item_tip = commit_id();
    let stale_tip = other_commit_id();
    let current = SecurityCheckState {
        tip: stale_tip,
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Running,
        fix_passes: None,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Start);
}

#[test]
fn a_running_check_waits() {
    let check = SecurityCheck::Always;
    let touches_paths = false;
    let item_tip = commit_id();
    let current = SecurityCheckState {
        tip: item_tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Running,
        fix_passes: None,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Wait);
}

#[test]
fn passed_skipped_and_allowed_merge() {
    for state in &[SecurityState::Passed, SecurityState::Skipped, SecurityState::Allowed] {
        let check = SecurityCheck::Always;
        let touches_paths = false;
        let item_tip = commit_id();
        let current = SecurityCheckState {
            tip: item_tip.clone(),
            task: Some("task-20261111-153001-k3x9".parse().unwrap()),
            agent: Some("investigator".parse().unwrap()),
            state: state.clone(),
            fix_passes: None,
        };

        let step = next(check, touches_paths, &item_tip, Some(&current));

        assert_eq!(step, SecurityStep::Merge, "Failed for state {state:?}");
    }
}

#[test]
fn blocked_and_refused_start_a_fix_pass() {
    for state in &[SecurityState::Blocked, SecurityState::Refused] {
        let check = SecurityCheck::Always;
        let touches_paths = false;
        let item_tip = commit_id();
        let current = SecurityCheckState {
            tip: item_tip.clone(),
            task: Some("task-20261111-153001-k3x9".parse().unwrap()),
            agent: Some("investigator".parse().unwrap()),
            state: state.clone(),
            fix_passes: None,
        };

        let step = next(check, touches_paths, &item_tip, Some(&current));

        assert_eq!(step, SecurityStep::FixPass, "Failed for state {state:?}");
    }
}

#[test]
fn asking_human_waits() {
    let check = SecurityCheck::Always;
    let touches_paths = false;
    let item_tip = commit_id();
    let current = SecurityCheckState {
        tip: item_tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::AskingHuman {
            question: NonZeroU32::MIN,
        },
        fix_passes: None,
    };

    let step = next(check, touches_paths, &item_tip, Some(&current));

    assert_eq!(step, SecurityStep::Wait);
}

#[test]
fn paths_mode_checks_a_touched_diff_like_always() {
    let tip = commit_id();
    assert_eq!(next(SecurityCheck::Paths, true, &tip, None), SecurityStep::Start);
    for (state, expected) in [
        (SecurityState::Running, SecurityStep::Wait),
        (SecurityState::Passed, SecurityStep::Merge),
        (SecurityState::Skipped, SecurityStep::Merge),
        (SecurityState::Blocked, SecurityStep::FixPass),
        (
            SecurityState::AskingHuman {
                question: NonZeroU32::MIN,
            },
            SecurityStep::Wait,
        ),
        (SecurityState::Allowed, SecurityStep::Merge),
        (SecurityState::Refused, SecurityStep::FixPass),
    ] {
        let mut current = SecurityCheckState {
            tip: tip.clone(),
            task: None,
            agent: None,
            state,
            fix_passes: None,
        };
        assert_eq!(next(SecurityCheck::Paths, true, &tip, Some(&current)), expected);
        current.tip = other_commit_id();
        assert_eq!(
            next(SecurityCheck::Paths, true, &tip, Some(&current)),
            SecurityStep::Start
        );
    }
}

#[test]
fn paths_mode_records_skip_for_an_untouched_diff_with_another_verdict() {
    let tip = commit_id();
    for state in [
        SecurityState::Running,
        SecurityState::Passed,
        SecurityState::Blocked,
        SecurityState::AskingHuman {
            question: NonZeroU32::MIN,
        },
        SecurityState::Allowed,
        SecurityState::Refused,
    ] {
        let current = SecurityCheckState {
            tip: tip.clone(),
            task: None,
            agent: None,
            state,
            fix_passes: None,
        };
        assert_eq!(
            next(SecurityCheck::Paths, false, &tip, Some(&current)),
            SecurityStep::Skip
        );
    }
    let stale = SecurityCheckState {
        tip: other_commit_id(),
        task: None,
        agent: None,
        state: SecurityState::Skipped,
        fix_passes: None,
    };
    assert_eq!(
        next(SecurityCheck::Paths, false, &tip, Some(&stale)),
        SecurityStep::Skip
    );
}

#[test]
fn only_option_a_or_the_word_allow_allows_the_change() {
    use crate::decide::security::answer_allows;
    use crate::questions::{OwnAnswer, Verdict};

    let own = |text: &str| Verdict::Own(OwnAnswer::try_from(text.to_owned()).unwrap());
    assert!(answer_allows(Some(&own("a"))));
    assert!(answer_allows(Some(&own("a) merge it"))));
    assert!(answer_allows(Some(&own("allow"))));
    assert!(answer_allows(Some(&own("A"))));
    assert!(!answer_allows(Some(&own("b"))));
    assert!(!answer_allows(Some(&own("ab"))));
    assert!(!answer_allows(Some(&own("refuse, a"))));
    assert!(
        !answer_allows(Some(&Verdict::Accept)),
        "ok accepts the recommended refusal"
    );
    assert!(!answer_allows(None));
}

#[test]
fn a_block_fixed_without_a_new_commit_is_checked_again() {
    use crate::decide::security::current_check;

    let tip = commit_id();
    let blocked = SecurityCheckState {
        tip: tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Blocked,
        fix_passes: Some(0),
    };
    assert_eq!(current_check(Some(&blocked), 1), None);

    let refused = SecurityCheckState {
        tip: tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Refused,
        fix_passes: Some(0),
    };
    assert_eq!(current_check(Some(&refused), 1), None);
}

#[test]
fn a_block_at_the_same_pass_still_waits_for_its_fix() {
    use crate::decide::security::current_check;

    let tip = commit_id();
    let blocked = SecurityCheckState {
        tip: tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Blocked,
        fix_passes: Some(1),
    };
    assert_eq!(current_check(Some(&blocked), 1), Some(&blocked));

    let refused = SecurityCheckState {
        tip: tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Refused,
        fix_passes: Some(2),
    };
    assert_eq!(current_check(Some(&refused), 2), Some(&refused));
}

#[test]
fn a_check_without_its_fix_passes_keeps_todays_answer() {
    use crate::decide::security::current_check;

    let tip = commit_id();
    let blocked = SecurityCheckState {
        tip: tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Blocked,
        fix_passes: None,
    };
    assert_eq!(current_check(Some(&blocked), 1), Some(&blocked));

    let refused = SecurityCheckState {
        tip: tip.clone(),
        task: Some("task-20261111-153001-k3x9".parse().unwrap()),
        agent: Some("investigator".parse().unwrap()),
        state: SecurityState::Refused,
        fix_passes: None,
    };
    assert_eq!(current_check(Some(&refused), 0), Some(&refused));
}

#[test]
fn other_security_states_unchanged_across_a_later_fix_pass() {
    use crate::decide::security::current_check;

    let tip = commit_id();
    for state in [
        SecurityState::Running,
        SecurityState::Passed,
        SecurityState::Skipped,
        SecurityState::AskingHuman {
            question: NonZeroU32::MIN,
        },
        SecurityState::Allowed,
    ] {
        let state_name = format!("{state:?}");
        let current = SecurityCheckState {
            tip: tip.clone(),
            task: None,
            agent: None,
            state,
            fix_passes: Some(0),
        };
        assert_eq!(
            current_check(Some(&current), 1),
            Some(&current),
            "{state_name} should survive a fix pass"
        );
    }
}

#[test]
fn a_future_security_pass_is_not_older_than_the_current_pass() {
    use crate::decide::security::current_check;

    for state in [SecurityState::Blocked, SecurityState::Refused] {
        let state_name = format!("{state:?}");
        let tip = commit_id();
        let current = SecurityCheckState {
            tip: tip.clone(),
            task: None,
            agent: None,
            state,
            fix_passes: Some(2),
        };

        let filtered = current_check(Some(&current), 1);

        assert_eq!(
            filtered,
            Some(&current),
            "{state_name}: a check saved at a later fix pass is not stale at an earlier one"
        );
        assert_eq!(
            next(SecurityCheck::Always, true, &tip, filtered),
            SecurityStep::FixPass,
            "{state_name}: the same-tip decision must survive the fix-pass filter"
        );
    }
}

#[test]
fn security_decisions_use_the_fix_pass_age() {
    use crate::decide::security::current_check;

    let tip = commit_id();
    for (state, fix_passes, expected) in [
        (SecurityState::Blocked, Some(0), SecurityStep::Start),
        (SecurityState::Refused, Some(0), SecurityStep::Start),
        (SecurityState::Blocked, Some(1), SecurityStep::FixPass),
        (SecurityState::Refused, Some(1), SecurityStep::FixPass),
        (SecurityState::Blocked, None, SecurityStep::FixPass),
        (SecurityState::Refused, None, SecurityStep::FixPass),
        (
            SecurityState::AskingHuman {
                question: NonZeroU32::MIN,
            },
            Some(0),
            SecurityStep::Wait,
        ),
    ] {
        let state_name = format!("{state:?}");
        let current = SecurityCheckState {
            tip: tip.clone(),
            task: None,
            agent: None,
            state,
            fix_passes,
        };
        let filtered = current_check(Some(&current), 1);

        assert_eq!(
            next(SecurityCheck::Always, true, &tip, filtered),
            expected,
            "{state_name} with fix_passes {fix_passes:?} at current count 1"
        );
    }
}

#[test]
fn input_none_returns_none() {
    use crate::decide::security::current_check;

    assert_eq!(current_check(None, 0), None);
    assert_eq!(current_check(None, 5), None);
}
