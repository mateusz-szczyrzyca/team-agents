//! The time shown on a dashboard line: the clock alone for a moment of the same local day as now, the full date and
//! time for any other.

use agent_core::local_time::Zone;
use agent_core::state::Timestamp;

/// Writes the moment `at` in `zone` for a line of the dashboard. `now` is the moment the page is built: a moment on
/// the same local date gives `HH:MM:SS`, any other gives `YYYY-MM-DD HH:MM:SS`. `None` means the clock could not be
/// read, and then every moment is shown in the full form.
pub(crate) fn shown(_zone: Zone, _at: Timestamp, _now: Option<Timestamp>) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
