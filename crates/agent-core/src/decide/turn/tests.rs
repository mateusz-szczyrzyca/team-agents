//! Contracts for pure turn selection, joining and deadlines.

use super::*;

fn config() -> Config {
    Config::from_toml_str(
        "[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n\
         [supervisors.zeta]\ncli = 'codex'\n[supervisors.alpha]\ncli = 'claude'\n\
         [supervisors.middle]\ncli = 'codex'\n",
    )
    .unwrap()
}

#[test]
fn the_supervisors_answer_in_table_order() {
    let mut turn = Turn::open(&config(), "M-1".parse().unwrap(), None);
    let mut participants = Vec::new();
    while let Some(part) = turn {
        assert_eq!(part.phase(), Phase::Queued);
        participants.push(part.current().to_string());
        turn = part.advance();
    }
    assert_eq!(participants, ["zeta", "alpha", "middle"]);
}

#[test]
fn a_named_supervisor_answers_alone() {
    let selected = "alpha".parse().unwrap();
    let turn = Turn::open(&config(), "M-1".parse().unwrap(), Some(&selected));

    assert_eq!(turn.as_ref().map(Turn::current), Some(&selected));
    assert_eq!(turn.unwrap().advance(), None);
}

#[test]
fn no_participant_is_selected_for_empty_config_or_unknown_name() {
    let message: RoomId = "M-1".parse().unwrap();
    assert_eq!(
        Turn::open(&Config::from_toml_str("").unwrap(), message.clone(), None),
        None
    );
    assert_eq!(Turn::open(&config(), message, Some(&"missing".parse().unwrap())), None);
}

#[test]
fn a_message_during_a_turn_joins_it() {
    let first: RoomId = "M-1".parse().unwrap();
    let latest: RoomId = "M-5".parse().unwrap();
    let mut turn = Turn::open(&config(), first.clone(), None).unwrap();
    turn.join(latest.clone());
    turn.join("M-2".parse().unwrap());

    assert_eq!(turn.latest(), &latest);
    assert_eq!(turn.first(), &first);
    assert_eq!(turn.current(), &"zeta".parse().unwrap());
    assert_eq!(turn.phase(), Phase::Queued);
    let next = turn.advance().unwrap();
    assert_eq!(next.latest(), &latest);
    assert_eq!(next.first(), &first);
    assert_eq!(next.current(), &"alpha".parse().unwrap());
}

#[test]
fn a_silent_supervisor_is_passed_after_turn_minutes() {
    let config = config();
    let at = "2026-12-28T12:00:00Z".parse().unwrap();
    let queued = Turn::open(&config, "M-1".parse().unwrap(), None).unwrap();
    assert!(!queued.expired("2026-12-29T12:00:00Z".parse().unwrap(), config.supervision()));
    let running = queued.started(at);
    assert_eq!(running.phase(), Phase::Running { started: at });
    let running = running.started("2026-12-28T12:05:00Z".parse().unwrap());
    for (now, expected) in [
        ("2026-12-28T11:59:59Z", false),
        ("2026-12-28T12:09:59.999999999Z", false),
        ("2026-12-28T12:10:00Z", true),
        ("2026-12-28T12:10:01Z", true),
    ] {
        assert_eq!(
            running.expired(now.parse().unwrap(), config.supervision()),
            expected,
            "{now}"
        );
    }
    let next = running.advance().unwrap();
    assert_eq!(next.current(), &"alpha".parse().unwrap());
    assert_eq!(next.phase(), Phase::Queued);
    assert!(!next.expired("2026-12-29T12:00:00Z".parse().unwrap(), config.supervision()));
}

#[test]
fn joining_a_running_turn_preserves_the_carrying_run_start() {
    let at = "2026-12-28T12:00:00Z".parse().unwrap();
    let mut turn = Turn::open(&config(), "M-1".parse().unwrap(), None).unwrap().started(at);
    turn.join("M-2".parse().unwrap());
    assert_eq!(turn.phase(), Phase::Running { started: at });
    assert_eq!(turn.latest(), &"M-2".parse().unwrap());
}

#[test]
fn the_configured_turn_limit_is_used_at_both_bounds() {
    for minutes in [1, 60] {
        let text = format!(
            "[supervision]\nturn_minutes = {minutes}\n[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[supervisors.only]\ncli = 'codex'\n"
        );
        let config = Config::from_toml_str(&text).unwrap();
        let at: Timestamp = "2026-12-28T12:00:00Z".parse().unwrap();
        let turn = Turn::open(&config, "M-1".parse().unwrap(), None).unwrap().started(at);
        let deadline = Timestamp::from_utc(at.as_utc() + time::SignedDuration::minutes(minutes)).unwrap();
        assert!(turn.expired(deadline, config.supervision()));
        let before = Timestamp::from_utc(deadline.as_utc() - time::SignedDuration::nanoseconds(1)).unwrap();
        assert!(!turn.expired(before, config.supervision()));
    }
}

#[test]
fn open_at_puts_the_current_lead_first_under_lead() {
    let config = Config::from_toml_str(
        "[supervision]\nagreement = 'lead'\nlead_hours = 1\n[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n\
         [supervisors.zeta]\ncli = 'codex'\n[supervisors.alpha]\ncli = 'claude'\n",
    )
    .unwrap();
    let since = "2026-12-30T00:00:00Z".parse().unwrap();
    let now = "2026-12-30T01:00:00Z".parse().unwrap();

    let turn = Turn::open_at(&config, "M-1".parse().unwrap(), None, since, now).unwrap();

    assert_eq!(turn.current(), &"alpha".parse().unwrap());
    assert_eq!(turn.advance().unwrap().current(), &"zeta".parse().unwrap());
}

#[test]
fn open_at_keeps_table_order_under_majority() {
    let config = Config::from_toml_str(
        "[supervision]\nagreement = 'majority'\nlead_hours = 1\n[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n\
         [supervisors.zeta]\ncli = 'codex'\n[supervisors.alpha]\ncli = 'claude'\n",
    )
    .unwrap();
    let since = "2026-12-30T00:00:00Z".parse().unwrap();
    let now = "2026-12-30T01:00:00Z".parse().unwrap();

    let turn = Turn::open_at(&config, "M-1".parse().unwrap(), None, since, now).unwrap();

    assert_eq!(turn.current(), &"zeta".parse().unwrap());
    assert_eq!(turn.advance().unwrap().current(), &"alpha".parse().unwrap());
}

#[test]
fn persisted_turns_cannot_reverse_messages_or_repeat_participants() {
    let turn = Turn::open(&config(), "M-1".parse().unwrap(), None).unwrap();
    let original = serde_json::to_value(&turn).unwrap();
    for (field, invalid) in [
        ("first", serde_json::json!("M-2")),
        ("remaining", serde_json::json!(["zeta"])),
        ("remaining", serde_json::json!(["alpha", "alpha"])),
    ] {
        let mut value = original.clone();
        value[field] = invalid;
        assert_eq!(
            serde_json::from_value::<Turn>(value).map_err(|error| error.classify()),
            Err(serde_json::error::Category::Data),
            "{field}"
        );
    }
}
