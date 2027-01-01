//! Fresh room request ids for this process: the system clock, a process-wide counter and the
//! process id are supplied to the pure generator of `agent-core`.

use std::sync::atomic::{AtomicU64, Ordering};

use agent_core::ids::RoomRequestId;

use crate::clock::SystemClock;

/// The count of fresh room request ids this process has named; only [`fresh`] touches it.
static FRESH_COUNT: AtomicU64 = AtomicU64::new(0);

/// A fresh room request id for one post of this process: the whole-second system time, the next
/// count of this process and the process id, all hexadecimal.
#[must_use]
pub fn fresh() -> RoomRequestId {
    let count = FRESH_COUNT.fetch_add(1, Ordering::Relaxed);
    RoomRequestId::fresh(&SystemClock, count, std::process::id())
}
