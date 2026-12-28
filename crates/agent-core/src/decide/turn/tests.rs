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
