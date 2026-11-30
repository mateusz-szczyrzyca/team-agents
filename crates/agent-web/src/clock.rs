//! The machine's clock and time zone, read when a page is built.

use agent_core::local_time::Zone;
use agent_core::state::Timestamp;
use agent_runtime::clock::SystemClock;
use time::{OffsetDateTime, UtcOffset};

/// The zone the pages show times in: the machine's own offset at each moment, so that a summer time shows as such.
pub(crate) fn machine_zone() -> Zone {
    Zone::Lookup(system_offset_at)
}

/// The machine's offset from UTC at `at`; a failure is the specified fallback of [`Zone::Lookup`], which shows UTC
/// marked as such.
fn system_offset_at(at: OffsetDateTime) -> Option<UtcOffset> {
    UtcOffset::local_offset_at(at).ok()
}

/// The moment the page is built, from the system clock; `None` when the clock cannot be read, and then the durations
/// of the open rounds are not shown.
pub(crate) fn page_clock() -> Option<Timestamp> {
    Timestamp::now(&SystemClock).ok()
}
