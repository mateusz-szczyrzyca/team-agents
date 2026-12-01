//! The time shown on a dashboard line: the clock alone for a moment of the same local day as now, the full date and
//! time for any other.

use agent_core::local_time::Zone;
use agent_core::state::Timestamp;

/// Writes the moment `at` in `zone` for a line of the dashboard. `now` is the moment the page is built: a moment on
/// the same local date gives `HH:MM:SS`, any other gives `YYYY-MM-DD HH:MM:SS`. `None` means the clock could not be
/// read, and then every moment is shown in the full form.
pub(crate) fn shown(zone: Zone, at: Timestamp, now: Option<Timestamp>) -> String {
    let text = zone.stamp(at);
    // Without a clock there is no day to compare with: the full form is the specified fallback.
    let Some(now) = now else {
        return text;
    };
    let today = zone.stamp(now);
    // The full form starts with the local date and a space; the clock is what follows it.
    match (text.split_once(' '), today.get(..10)) {
        (Some((date, clock)), Some(day)) if date == day => clock.to_owned(),
        _ => text,
    }
}

#[cfg(test)]
mod tests;
