//! The pages of the rounds: the list `/rounds` and one round `/round/<id>`. Read-only; every value goes through the
//! escaping builder of this crate.

use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};

/// How many rounds one page of the list shows.
pub(crate) const PAGE_SIZE: usize = 50;

/// The HTML of page `page` (1-based) of the rounds list, `per_page` rounds to a page; `now` is the moment the page is
/// built, `None` when the clock could not be read.
pub(crate) fn rounds_page_at(
    _state: &State,
    _zone: Zone,
    _now: Option<Timestamp>,
    _page: usize,
    _per_page: usize,
) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
