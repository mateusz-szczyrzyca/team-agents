//! The stable event emitted when the daemon repairs a crossed pair.
use agent_core::log::{LogEvent, LogLevel};

#[test]
fn members_traded_is_an_info_event_with_a_stable_name() {
    let event = "members_traded".parse::<LogEvent>();
    assert!(
        matches!(event, Ok(event) if event.as_str() == "members_traded" && event.level() == LogLevel::Info),
        "{event:?}"
    );
}
