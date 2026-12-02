//! The lines of the shares of a team in the tasks view, and their absence from the short view.

use agent_core::local_time::Zone;
use agent_core::protocol::TeamSummary;
use agent_core::state::{ReturnReason, ShareRecord, ShareState, Timestamp};
use time::UtcOffset;

use super::lines;
use crate::commands::status::{Detail, View, render_in};
use crate::fixtures::team_state;

/// A time of the day on 2 December 2026, UTC.
fn utc(text: &str) -> Timestamp {
    format!("2026-12-02T{text}Z").parse().unwrap()
}

/// Team 0 of the fixtures with one share of item 1.1 in `state`.
fn team_with(state: ShareState) -> TeamSummary {
    let mut team = TeamSummary::from(&team_state().teams()[0]);
    team.shares = vec![ShareRecord::new("1.1#2".parse().unwrap(), state)];
    team
}

fn haiku() -> agent_core::ids::AgentName {
    "claude-haiku".parse().unwrap()
}

#[test]
fn each_share_state_has_its_line_with_the_time_of_its_last_move() {
    let rows = [
        (
            ShareState::Waiting { since: utc("14:00:00") },
            "share 1.1#2  waiting since 14:00",
        ),
        (
            ShareState::Given {
                to: haiku(),
                task: "task-20261202-140000-k3x9".parse().unwrap(),
                at: utc("14:10:00"),
                reminded: false,
            },
            "share 1.1#2  given to claude-haiku 14:10",
        ),
        (
            ShareState::Given {
                to: haiku(),
                task: "task-20261202-140000-k3x9".parse().unwrap(),
                at: utc("14:10:00"),
                reminded: true,
            },
            "share 1.1#2  given to claude-haiku 14:10 (reminded)",
        ),
        (
            ShareState::Answered {
                by: haiku(),
                at: utc("14:40:00"),
            },
            "share 1.1#2  answered by claude-haiku 14:40",
        ),
        (
            ShareState::Returned {
                at: utc("15:10:00"),
                why: ReturnReason::NotAnswered,
            },
            "share 1.1#2  returned 15:10 (not answered)",
        ),
        (
            ShareState::Returned {
                at: utc("15:10:00"),
                why: ReturnReason::NoFreeMember,
            },
            "share 1.1#2  returned 15:10 (no free member)",
        ),
        (
            ShareState::Returned {
                at: utc("15:10:00"),
                why: ReturnReason::MemberGone,
            },
            "share 1.1#2  returned 15:10 (member gone)",
        ),
        (
            ShareState::Dropped { at: utc("15:00:00") },
            "share 1.1#2  dropped 15:00",
        ),
    ];
    for (state, expected) in rows {
        let team = team_with(state.clone());
        assert_eq!(
            lines(&team, Zone::Fixed(UtcOffset::UTC)),
            vec![expected.to_owned()],
            "for {state:?}"
        );
    }
}

#[test]
fn a_team_without_shares_has_no_share_lines() {
    let team = TeamSummary::from(&team_state().teams()[0]);
    assert_eq!(lines(&team, Zone::Fixed(UtcOffset::UTC)), Vec::<String>::new());
}

#[test]
fn the_tasks_view_lists_each_share_of_the_team() {
    let team = team_with(ShareState::Waiting { since: utc("14:00:00") });
    let rendered = render_in(
        &[team],
        View::Full,
        Detail::Tasks,
        &|_| None,
        &|_| String::new(),
        Zone::Fixed(UtcOffset::UTC),
    );
    assert!(
        rendered.contains("\n    share 1.1#2  waiting since 14:00\n"),
        "{rendered}"
    );
}

#[test]
fn the_short_view_has_no_share_lines() {
    let team = team_with(ShareState::Waiting { since: utc("14:00:00") });
    let rendered = render_in(
        &[team],
        View::Full,
        Detail::Short,
        &|_| None,
        &|_| String::new(),
        Zone::Fixed(UtcOffset::UTC),
    );
    assert!(!rendered.contains("share 1.1#2"), "{rendered}");
}
