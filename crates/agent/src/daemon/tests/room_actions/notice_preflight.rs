//! Tests for Notify preflight refusal.

use super::*;
use agent_core::protocol::{Command, FailureKind, NotifyRequest};
use std::num::NonZeroUsize;

/// Helper to create a state with a max room entry.
fn state_with_max_entry() -> io::Result<State> {
    let mut state = solo_state();
    let entry = RoomEntry {
        id: "M-18446744073709551615".parse().map_err(io::Error::other)?,
        at: at(0),
        from: RoomAuthor::Daemon,
        kind: RoomKind::Message,
        text: "max entry".to_owned().try_into().map_err(io::Error::other)?,
        to: None,
        reply_to: None,
    };
    // Keep a large number so the entry stays.
    state.record_room(entry, NonZeroUsize::new(200).unwrap());
    Ok(state)
}

#[tokio::test]
async fn notify_preflight_refused_one_supervisor() -> io::Result<()> {
    // One supervisor with notify permission.
    let supervisor_config = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"notify\"]\n[accounts.example]\nowner = \"example\"\n";
    let state = state_with_max_entry()?;
    let mut f = setup_with(&state, supervisor_config).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let outcome = request(
        &mut socket,
        Some(&alpha),
        Command::Notify(NotifyRequest {
            title: "test".into(),
            text: "preflight should refuse".into(),
        }),
    )
    .await?;
    assert!(matches!(outcome, Outcome::Error { error } if error.kind == FailureKind::Refused));
    // No new notification should be recorded.
    assert_eq!(f.notifications(), Vec::<String>::new());
    // Room entries unchanged (still only the max entry).
    assert_eq!(f.state().room().len(), 1);
    f.stop().await.map_err(io::Error::other)
}

#[tokio::test]
async fn notify_preflight_refused_two_supervisors() -> io::Result<()> {
    // Two supervisors, both with notify permission.
    let supervisor_config = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"notify\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"notify\"]\n[accounts.example]\nowner = \"example\"\n";
    let state = state_with_max_entry()?;
    let mut f = setup_with(&state, supervisor_config).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut socket = connect(&f.home.supervisor_socket_file()).await?;
    let outcome = request(
        &mut socket,
        Some(&alpha),
        Command::Notify(NotifyRequest {
            title: "test".into(),
            text: "preflight should refuse".into(),
        }),
    )
    .await?;
    assert!(matches!(outcome, Outcome::Error { error } if error.kind == FailureKind::Refused));
    assert_eq!(f.notifications(), Vec::<String>::new());
    assert_eq!(f.state().room().len(), 1);
    f.stop().await.map_err(io::Error::other)
}
