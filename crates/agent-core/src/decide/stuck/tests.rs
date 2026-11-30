use super::*;
use crate::decide::asleep::{AsleepStep, asleep_step};
use crate::status::RunOutcome;

const MAY_SLEEP: Duration = Duration::from_mins(5);

/// How a member's last run ended when it went to sleep.
const SLEEPING: RunEnd = RunEnd::Reported {
    outcome: RunOutcome::Sleeping,
};

/// The crew of a lead that works and two members that sleep.
const WORKING_LEAD: [TaskStatus; 3] = [TaskStatus::Running, TaskStatus::Waiting, TaskStatus::Waiting];

/// A member that sleeps with its item unfinished for longer than a task may, in a team whose lead works.
fn stuck<'a>(tasks: &'a [TaskStatus], last_run: &'a RunEnd) -> Sleeper<'a> {
    Sleeper {
        role: Role::Member,
        status: TaskStatus::Waiting,
        last_run: Some(last_run),
        has_item: true,
        open_investigation: false,
        open_delegation: false,
        quiet_for: Duration::from_secs(301),
        steps_taken: 0,
        team: Team {
            unfinished: true,
            tasks,
            lead_done: false,
            standing_item: false,
            quiet_for: Duration::from_secs(301),
            may_sleep: MAY_SLEEP,
            woken: 0,
            wake_limit: 2,
        },
    }
}

// Rule: a member that sleeps with its item unfinished while the lead works is woken.
#[test]
fn a_member_asleep_with_its_item_while_the_lead_works_is_woken() {
    let sleeper = stuck(&WORKING_LEAD, &SLEEPING);

    assert_eq!(stuck_step(&sleeper), StuckStep::WakeMember);
    // A member whose task waits for the lead's message, with a third member at work, is the same case.
    let tasks = [TaskStatus::Waiting, TaskStatus::Waiting, TaskStatus::Running];
    assert_eq!(stuck_step(&stuck(&tasks, &SLEEPING)), StuckStep::WakeMember);
}

// Rule: a member is left until it has been quiet for the time a task may sleep.
#[test]
fn a_member_quiet_for_less_than_asleep_minutes_is_left() {
    let sleeper = Sleeper {
        quiet_for: Duration::from_secs(299),
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };
    let at_limit = Sleeper {
        quiet_for: MAY_SLEEP,
        ..sleeper
    };

    assert_eq!(stuck_step(&sleeper), StuckStep::Nothing);
    assert_eq!(stuck_step(&at_limit), StuckStep::WakeMember);
}

// Rule: only a run that ended with SLEEPING leaves a member stuck; any other end is somebody else's business.
#[test]
fn a_member_whose_last_run_was_done_is_left() {
    assert_eq!(stuck_step(&stuck(&WORKING_LEAD, &SLEEPING)), StuckStep::WakeMember);
    for end in [
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
        RunEnd::Reported {
            outcome: RunOutcome::Questions,
        },
        RunEnd::Reported {
            outcome: RunOutcome::Failed,
        },
        RunEnd::Reported {
            outcome: RunOutcome::Excluded,
        },
        RunEnd::NoStatus { exit_code: Some(0) },
        RunEnd::RateLimited,
        RunEnd::Hung,
        RunEnd::TurnLimit,
        RunEnd::Stopped,
    ] {
        assert_eq!(stuck_step(&stuck(&WORKING_LEAD, &end)), StuckStep::Nothing, "{end:?}");
    }
    let never_ran = Sleeper {
        last_run: None,
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };
    assert_eq!(stuck_step(&never_ran), StuckStep::Nothing);
}

// Rule: a member that is not the assignee of an unfinished item has nothing to be stuck on.
#[test]
fn a_member_without_an_item_of_its_own_is_left() {
    let sleeper = Sleeper {
        has_item: false,
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };

    assert_eq!(stuck_step(&stuck(&WORKING_LEAD, &SLEEPING)), StuckStep::WakeMember);
    assert_eq!(stuck_step(&sleeper), StuckStep::Nothing);
}

// Rule: a member that waits for its investigation or for its worker waits for something that ends by itself.
#[test]
fn a_member_with_an_open_investigation_or_delegation_is_left() {
    let investigating = Sleeper {
        open_investigation: true,
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };
    let delegating = Sleeper {
        open_delegation: true,
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };

    assert_eq!(stuck_step(&stuck(&WORKING_LEAD, &SLEEPING)), StuckStep::WakeMember);
    assert_eq!(stuck_step(&investigating), StuckStep::Nothing);
    assert_eq!(stuck_step(&delegating), StuckStep::Nothing);
}

// Rule: when every task of the team sleeps, the team watch acts instead, so a member is never told twice.
#[test]
fn a_whole_team_asleep_is_left_to_the_team_watch() {
    let tasks = [TaskStatus::Waiting, TaskStatus::Waiting, TaskStatus::Waiting];
    let sleeper = stuck(&tasks, &SLEEPING);

    assert_eq!(stuck_step(&stuck(&WORKING_LEAD, &SLEEPING)), StuckStep::WakeMember);
    assert_eq!(asleep_step(&sleeper.team), AsleepStep::WakeLead);
    assert_eq!(stuck_step(&sleeper), StuckStep::Nothing);
    // The team watch having spent its wake-ups tells the human; the member is left to it all the same.
    let spent = Sleeper {
        team: Team {
            woken: 2,
            ..sleeper.team
        },
        ..sleeper
    };
    assert_eq!(asleep_step(&spent.team), AsleepStep::TellHuman);
    assert_eq!(stuck_step(&spent), StuckStep::Nothing);
}

// Rule: the steps go member, lead, human, one per count of steps already taken.
#[test]
fn the_second_time_the_lead_is_told_and_the_third_time_the_human() {
    let at = |steps_taken, quiet_for| Sleeper {
        steps_taken,
        quiet_for,
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };
    let twice = MAY_SLEEP * 2;

    assert_eq!(stuck_step(&at(0, MAY_SLEEP)), StuckStep::WakeMember);
    assert_eq!(stuck_step(&at(1, MAY_SLEEP)), StuckStep::TellLead);
    assert_eq!(stuck_step(&at(2, twice)), StuckStep::TellHuman);
    // The human is told again at every look until the count is cleared; the daemon announces it once.
    assert_eq!(stuck_step(&at(3, twice)), StuckStep::TellHuman);
    assert_eq!(stuck_step(&at(u32::MAX, twice)), StuckStep::TellHuman);
}

// Rule: the lead gets a new `may_sleep` of quiet to act on what it was told before the human is told.
#[test]
fn the_human_is_told_only_after_a_new_wait_since_the_lead() {
    let at = |steps_taken, quiet_for| Sleeper {
        steps_taken,
        quiet_for,
        ..stuck(&WORKING_LEAD, &SLEEPING)
    };
    let just_short = Duration::from_secs(599);

    assert_eq!(stuck_step(&at(1, MAY_SLEEP)), StuckStep::TellLead);
    assert_eq!(
        stuck_step(&at(2, MAY_SLEEP + Duration::from_secs(1))),
        StuckStep::Nothing
    );
    assert_eq!(stuck_step(&at(2, just_short)), StuckStep::Nothing);
    assert_eq!(stuck_step(&at(3, just_short)), StuckStep::Nothing);
    assert_eq!(stuck_step(&at(2, MAY_SLEEP * 2)), StuckStep::TellHuman);
}

// Rule: only a member of a team can be stuck, and only while its task waits.
#[test]
fn a_lead_a_soloist_and_a_worker_are_never_stuck() {
    assert_eq!(stuck_step(&stuck(&WORKING_LEAD, &SLEEPING)), StuckStep::WakeMember);
    for role in [
        Role::Coordinator,
        Role::Solo,
        Role::Worker,
        Role::Reviewer,
        Role::Investigator,
    ] {
        let sleeper = Sleeper {
            role,
            ..stuck(&WORKING_LEAD, &SLEEPING)
        };

        assert_eq!(stuck_step(&sleeper), StuckStep::Nothing, "{role:?}");
    }
    for status in [
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Questions,
        TaskStatus::Paused,
        TaskStatus::Done,
        TaskStatus::Failed,
        TaskStatus::Stopped,
    ] {
        let sleeper = Sleeper {
            status,
            ..stuck(&WORKING_LEAD, &SLEEPING)
        };

        assert_eq!(stuck_step(&sleeper), StuckStep::Nothing, "{status:?}");
    }
}
