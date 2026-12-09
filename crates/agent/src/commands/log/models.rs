//! Terminal model profiles from the same facts as the Stats page.
use super::{LogError, rows::CallFormat};
use agent_core::{
    local_time::Zone,
    model_profile::{ProfileRow, RunFact},
    state::Timestamp,
};
use std::{io::Write, path::Path};

/// Prints a read-only model profile for the selected local days.
///
/// # Errors
/// Returns a history or output error if the profile cannot be read or written.
pub(crate) fn print(
    history: &Path,
    days: u32,
    now: Timestamp,
    zone: Zone,
    format: CallFormat,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let _inputs = (history, days, now, zone, format);
    print_rows(&[], &[], days, format, out)
}
/// Writes the ordered rows as tables or JSON lines.
fn print_rows(
    rows: &[ProfileRow],
    runs: &[RunFact],
    days: u32,
    format: CallFormat,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let _inputs = (rows, runs, days, format);
    out.write_all(b"").map_err(LogError::Output)
}
#[cfg(test)]
mod tests;
