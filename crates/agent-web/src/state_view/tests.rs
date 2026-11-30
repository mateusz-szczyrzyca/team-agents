//! The reading of the state file for the pages: its size bound, and a state file that is not JSON.

use super::*;
use agent_core::config::AbsolutePath;
use agent_core::state::MAX_STATE_BYTES;
use agent_runtime::store::Home;

/// A home whose state file holds `text`; the directory is removed when the returned guard is dropped.
fn home_with_state(text: &str) -> (tempfile::TempDir, Home) {
    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&root);
    std::fs::write(home.state_file(), text).unwrap();
    (directory, home)
}

#[tokio::test]
async fn a_state_file_over_the_limit_is_refused_as_too_large() {
    let (_directory, home) = home_with_state("0123456789abcdef");

    let error = read_state_within(&home, 8).await.unwrap_err();

    assert!(matches!(error, StateReadError::TooLarge { max: 8, .. }));
}

#[tokio::test]
async fn a_state_file_at_the_limit_is_read_and_refused_only_as_invalid() {
    let (_directory, home) = home_with_state("{}");

    let error = read_state_within(&home, 2).await.unwrap_err();

    assert!(matches!(error, StateReadError::Invalid { .. }));
}

#[tokio::test]
async fn a_state_file_that_is_not_json_is_refused_as_invalid() {
    let (_directory, home) = home_with_state("not json");

    let error = read_state_within(&home, MAX_STATE_BYTES).await.unwrap_err();

    assert!(matches!(error, StateReadError::Invalid { .. }));
}
