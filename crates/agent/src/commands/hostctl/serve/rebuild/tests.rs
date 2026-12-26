//! Unit tests of the decisions of a rebuild that the process tests cannot reach: how many passes a rebuild may make.

use super::{MAX_PASSES, may_start_over};

#[test]
fn a_rebuild_starts_over_only_while_it_has_passes_left() {
    assert!(may_start_over(1), "the first pass may be followed by a start-over");
    assert!(may_start_over(MAX_PASSES - 1), "the last start-over is allowed");
    assert!(
        !may_start_over(MAX_PASSES),
        "a rebuild that used all its passes is refused"
    );
}
