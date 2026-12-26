//! Unit tests of the single-flight slot of `agent hostctl serve`.

use agent_core::hostctl::HostVerb;

use std::path::Path;

use agent_core::hostctl::HostConfig;

use super::{Slot, clone_notice};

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

/// The configuration of a hostctl.toml written before the origin was pinned: it has the removed `clone` key.
const OLD_FILE: &str = include_str!("../../../../../agent-core/tests/fixtures/hostctl-clone-without-origin.toml");

#[test]
fn the_start_notice_names_the_removed_clone_key_when_the_file_has_it() {
    let config = HostConfig::from_toml_str(OLD_FILE, Some(Path::new("/run/user/1000"))).expect("the old file is read");

    let notice = clone_notice(&config);

    assert!(
        notice
            .as_deref()
            .is_some_and(|text| text.contains("clone") && text.contains("origin")),
        "the notice says the clone key is no longer used and names the origin; got {notice:?}"
    );
}

#[test]
fn there_is_no_start_notice_when_the_file_has_no_clone_key() {
    let text = OLD_FILE.replace("clone = \"/home/you/team-agents\"\n", "");
    let config = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000"))).expect("the file is read");

    assert_eq!(clone_notice(&config), None);
}
