//! The memo holds what was inserted, at most its capacity of keys, and drops the oldest inserted key first.

use super::Memo;

#[test]
fn get_is_none_on_an_empty_memo_and_some_after_an_insert() {
    let memo = Memo::new(3);
    assert_eq!(memo.get(&1), None::<&str>);

    memo.insert(1, "a");

    assert_eq!(memo.get(&1), Some("a"));
}

#[test]
fn insert_of_a_new_key_at_capacity_drops_the_oldest_key() {
    let memo = Memo::new(3);
    for (key, value) in [(1, "a"), (2, "b"), (3, "c"), (4, "d")] {
        memo.insert(key, value);
    }

    let held: Vec<_> = (1..=4).map(|key| memo.get(&key)).collect();
    assert_eq!(held, [None, Some("b"), Some("c"), Some("d")]);
}

#[test]
fn insert_of_a_held_key_keeps_its_place_in_the_order() {
    let memo = Memo::new(3);
    for (key, value) in [(1, "a"), (2, "b"), (3, "c"), (1, "z"), (4, "d")] {
        memo.insert(key, value);
    }

    assert_eq!(memo.get(&1), None);
    assert_eq!(memo.get(&2), Some("b"));
}

#[test]
fn insert_of_a_held_key_replaces_its_value() {
    let memo = Memo::new(3);
    memo.insert(1, "a");

    memo.insert(1, "z");

    assert_eq!(memo.get(&1), Some("z"));
}

#[test]
fn a_memo_of_capacity_zero_holds_nothing() {
    let memo = Memo::new(0);

    memo.insert(1, "a");

    assert_eq!(memo.get(&1), None);
}
