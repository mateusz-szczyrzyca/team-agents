use std::collections::BTreeMap;
use std::time::Duration;

use super::*;

/// The resource of the tests.
fn rp2350() -> CheckName {
    CheckName::try_from(String::from("rp2350")).expect("a valid check name")
}

/// A lock for the resource of the tests, with a hold of 30 minutes and a wait of 60.
fn lock() -> Lock {
    let limits = BTreeMap::from([(rp2350(), Limits::new(Duration::from_mins(30), Duration::from_mins(60)))]);
    Lock::new(limits)
}

/// The time `minute` minutes after 10:00 UTC on the day of the tests.
fn at(minute: u32) -> Timestamp {
    format!("2026-12-24T{:02}:{:02}:00Z", 10 + minute / 60, minute % 60)
        .parse()
        .expect("a valid timestamp")
}

/// A caller of the resource of the tests, for the task `task` (a number), asking at `minute`.
fn caller(task: u32, minute: u32) -> Caller {
    let task = format!("task-20261224-0{task:02}000-0000")
        .parse()
        .expect("a valid task id");
    Caller {
        task,
        what: Use::Command(String::from("flash")),
        at: at(minute),
    }
}

#[test]
fn the_first_caller_holds_and_the_next_waits_in_order() {
    let mut lock = lock();

    assert_eq!(lock.acquire(&rp2350(), caller(1, 0)), Ok(Acquisition::Holds));
    assert_eq!(
        lock.acquire(&rp2350(), caller(2, 1)),
        Ok(Acquisition::Waits { ahead: 1 })
    );
    assert_eq!(
        lock.acquire(&rp2350(), caller(3, 2)),
        Ok(Acquisition::Waits { ahead: 2 })
    );
    assert_eq!(lock.holder(&rp2350()), Some(&caller(1, 0)));
    assert_eq!(lock.waiting(&rp2350()), 2);
}

#[test]
fn a_release_hands_the_device_to_the_next_in_line() {
    let mut lock = lock();
    lock.acquire(&rp2350(), caller(1, 0)).expect("declared");
    lock.acquire(&rp2350(), caller(2, 1)).expect("declared");

    let first = lock.release(&rp2350(), &caller(1, 0).task, at(5)).expect("declared");
    let released = Release::Released {
        held_for: Duration::from_mins(5),
        next: Some(Caller {
            at: at(5),
            ..caller(2, 1)
        }),
    };

    assert_eq!(first, released);
    assert_eq!(
        lock.holder(&rp2350()),
        Some(&Caller {
            task: caller(2, 1).task,
            what: caller(2, 1).what,
            at: at(5)
        })
    );
    assert_eq!(lock.waiting(&rp2350()), 0);
    assert_eq!(lock.release(&rp2350(), &caller(1, 0).task, at(6)), Ok(Release::NotHeld));
}

#[test]
fn a_holder_past_hold_minutes_is_to_be_stopped() {
    let mut lock = lock();
    lock.acquire(&rp2350(), caller(1, 0)).expect("declared");

    assert_eq!(lock.expire(at(29)), Expiry::default());
    assert_eq!(
        lock.expire(at(30)),
        Expiry {
            stop: vec![Expired {
                resource: rp2350(),
                caller: caller(1, 0)
            }],
            refused: Vec::new()
        }
    );
    assert_eq!(lock.holder(&rp2350()), Some(&caller(1, 0)));
}

#[test]
fn a_waiter_past_wait_minutes_is_refused() {
    let mut lock = lock();
    lock.acquire(&rp2350(), caller(1, 0)).expect("declared");
    lock.acquire(&rp2350(), caller(2, 1)).expect("declared");

    assert_eq!(lock.expire(at(60)).refused, Vec::new());
    assert_eq!(
        lock.expire(at(61)),
        Expiry {
            stop: vec![Expired {
                resource: rp2350(),
                caller: caller(1, 0)
            }],
            refused: vec![Expired {
                resource: rp2350(),
                caller: caller(2, 1)
            }],
        }
    );
    assert_eq!(lock.waiting(&rp2350()), 0);
}

#[test]
fn an_undeclared_resource_is_refused_by_acquire() {
    let mut lock = lock();
    let other = CheckName::try_from(String::from("other")).expect("a valid check name");

    assert_eq!(lock.acquire(&other, caller(1, 0)), Err(UnknownResource { name: other }));
}

#[test]
fn each_release_hands_the_lock_on_to_the_next_of_two_waiters() {
    let mut lock = lock();
    lock.acquire(&rp2350(), caller(1, 0)).expect("declared");
    lock.acquire(&rp2350(), caller(2, 1)).expect("declared");
    lock.acquire(&rp2350(), caller(3, 2)).expect("declared");

    let first = lock.release(&rp2350(), &caller(1, 0).task, at(5)).expect("declared");
    let second = lock.release(&rp2350(), &caller(2, 1).task, at(7)).expect("declared");

    assert_eq!(
        first,
        Release::Released {
            held_for: Duration::from_mins(5),
            next: Some(Caller {
                at: at(5),
                ..caller(2, 1)
            }),
        }
    );
    assert_eq!(
        second,
        Release::Released {
            held_for: Duration::from_mins(2),
            next: Some(Caller {
                at: at(7),
                ..caller(3, 2)
            }),
        }
    );
    assert_eq!(
        lock.holder(&rp2350()).map(|holder| holder.task.clone()),
        Some(caller(3, 2).task)
    );
    assert_eq!(lock.waiting(&rp2350()), 0);
}

#[test]
fn a_caller_that_holds_or_waits_already_is_answered_so_and_keeps_its_place() {
    let mut lock = lock();
    assert_eq!(lock.acquire(&rp2350(), caller(1, 0)), Ok(Acquisition::Holds));
    assert_eq!(lock.acquire(&rp2350(), caller(1, 1)), Ok(Acquisition::AlreadyHolds));
    assert_eq!(
        lock.acquire(&rp2350(), caller(2, 2)),
        Ok(Acquisition::Waits { ahead: 1 })
    );
    assert_eq!(lock.acquire(&rp2350(), caller(2, 3)), Ok(Acquisition::AlreadyWaits));
    assert_eq!(lock.waiting(&rp2350()), 1);
    assert_eq!(lock.holder(&rp2350()), Some(&caller(1, 0)));
}

#[test]
fn a_waiter_can_leave_the_line_and_a_holder_is_not_taken_off_it() {
    let mut lock = lock();
    lock.acquire(&rp2350(), caller(1, 0)).expect("declared");
    lock.acquire(&rp2350(), caller(2, 1)).expect("declared");

    assert_eq!(lock.leave(&rp2350(), &caller(2, 1).task), Ok(true));
    assert_eq!(lock.leave(&rp2350(), &caller(2, 1).task), Ok(false));
    assert_eq!(lock.leave(&rp2350(), &caller(1, 0).task), Ok(false));
    assert_eq!(lock.holder(&rp2350()), Some(&caller(1, 0)));
    assert_eq!(lock.waiting(&rp2350()), 0);
}
