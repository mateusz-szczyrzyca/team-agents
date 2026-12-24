//! Unit tests of the single-flight slot of `agent hostctl serve`.

use agent_core::hostctl::HostVerb;

use super::Slot;

#[test]
fn a_second_request_is_refused_with_the_verb_that_runs() {
    let slot = Slot::new();
    let _guard = slot
        .try_take(HostVerb::Status)
        .expect("a free slot takes the first request");
    assert_eq!(slot.try_take(HostVerb::Notify).err(), Some(HostVerb::Status));
}

#[test]
fn the_slot_is_free_again_when_the_running_request_ends() {
    let slot = Slot::new();
    let guard = slot.try_take(HostVerb::Status).ok();
    drop(guard);
    slot.try_take(HostVerb::Notify).expect("the slot is free again");
}
