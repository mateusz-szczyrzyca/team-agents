//! The shares of a team's items in the tasks view: one line per share, with its state and the time of its last move.

#[cfg(test)]
mod tests;

use agent_core::local_time::Zone;
use agent_core::protocol::TeamSummary;
use agent_core::state::{ReturnReason, ShareRecord, ShareState};

/// The lines of the team's shares, one per share in the order they were opened; empty for a team without shares.
pub(super) fn lines(team: &TeamSummary, zone: Zone) -> Vec<String> {
    team.shares.iter().map(|record| line(record, zone)).collect()
}

/// One share's line: its ID, then what happened to it and the time of that move, in `zone`.
fn line(record: &ShareRecord, zone: Zone) -> String {
    let text = match record.state() {
        ShareState::Waiting { since } => format!("waiting since {}", zone.clock_minute(*since)),
        ShareState::Given { to, at, reminded, .. } => format!(
            "given to {to} {}{}",
            zone.clock_minute(*at),
            if *reminded { " (reminded)" } else { "" }
        ),
        ShareState::Answered { by, at } => format!("answered by {by} {}", zone.clock_minute(*at)),
        ShareState::Returned { at, why } => {
            format!("returned {} ({})", zone.clock_minute(*at), reason(*why))
        }
        ShareState::Dropped { at } => format!("dropped {}", zone.clock_minute(*at)),
    };
    format!("share {}  {text}", record.id())
}

/// Why a share went back to its holder, in words for a person.
fn reason(why: ReturnReason) -> &'static str {
    match why {
        ReturnReason::NoFreeMember => "no free member",
        ReturnReason::NotAnswered => "not answered",
        ReturnReason::MemberGone => "member gone",
    }
}
