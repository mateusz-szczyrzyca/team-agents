use super::*;
use crate::config::{Config, Plan as Policy};
use crate::ids::ItemId;
use crate::ids::TaskId;
use crate::kinds::Role;
use crate::plan::{Plan, parse_plan};
use crate::state::{Member, Participant, PlanFault, PlanKeeping, PlanReason, PlanStage, RunEnd, StepMismatch};
use crate::status::RunOutcome;

/// The end of a run of the agent that reports `outcome`.
fn ended(outcome: RunOutcome) -> RunEnd {
    RunEnd::Reported { outcome }
}

/// What the reader says of `text`: the plan, or why it does not parse.
fn read(text: &str) -> PlanRead {
    match parse_plan(text) {
        Ok(plan) => PlanRead::Parsed(plan),
        Err(error) => PlanRead::unreadable(&error),
    }
}

/// The task of the members the tests make.
fn task(n: u32) -> TaskId {
    format!("task-20261111-1530{n:02}-k3x9").parse().expect("a task")
}

/// The participant of the members the tests make.
fn normal(name: &str) -> Participant {
    Participant::Normal(name.parse().expect("an agent"))
}

/// The plan of `text`, which must parse.
fn plan(text: &str) -> Plan {
    parse_plan(text).expect("the plan parses")
}

/// An item ID.
fn item(text: &str) -> ItemId {
    text.parse().expect("an item")
}

/// A plan with a step done and a step given up: nothing is left.
const DONE: &str = "1. Work\n[x] 1.1 Write it\n    Check: reviewer\n[-] 1.2 Skip it\n    Not needed.\n";
/// A plan with a step in hand and one still to do.
const IN_HAND: &str = "1. Work\n[>] 1.1 Write it\n[ ] 1.2 Check it\n";
/// A plan with a step whose mark is not one of the four.
const BAD_MARK: &str = "1. Work\n[!] 1.1 Write it\n";

/// What a task keeps after `sent_back` send-backs, in `stage`.
fn keeping(sent_back: u32, stage: PlanStage) -> PlanKeeping {
    let mut member = Member::new(task(1), normal("codex-1"));
    for _ in 0..sent_back {
        member.send_back(PlanReason::Missing);
    }
    if let PlanStage::Asked { question } = stage {
        member.plan_asked(question);
    }
    if stage == PlanStage::Released {
        member.release_plan();
    }
    member.plan().cloned().expect("the member keeps its plan")
}

/// The plan roles of a file without `[plan]`.
fn policy() -> Policy {
    Policy::default()
}

/// The policy of the `[plan]` table `table`, read as the configuration reads it.
fn policy_of(table: &str) -> Policy {
    let config = Config::from_toml_str(table).expect("the plan table is valid");
    config.plan().clone()
}

#[test]
fn a_run_that_reports_done_with_a_clean_plan_goes_on() {
    let end = ended(RunOutcome::Done);
    let read = read(DONE);
    let previous = plan("1. Work\n[ ] 1.1 Write it\n[-] 1.2 Skip it\n    Not needed.\n");
    let fixing = keeping(0, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &read,
        earlier: std::slice::from_ref(&previous),
        keeping: Some(&fixing),
        policy: &policy(),
    });

    assert_eq!(verdict, PlanVerdict::Accept);
}

#[test]
fn a_run_that_ends_with_another_status_is_never_sent_back_for_its_plan() {
    let missing = PlanRead::Missing;
    let keeping = keeping(0, PlanStage::Open);

    for end in [
        ended(RunOutcome::Questions),
        ended(RunOutcome::Failed),
        ended(RunOutcome::Sleeping),
        ended(RunOutcome::Excluded),
        RunEnd::Hung,
        RunEnd::Stopped,
        RunEnd::TurnLimit,
        RunEnd::RateLimited,
    ] {
        let verdict = decide_plan(PlanFacts {
            role: Role::Member,
            end: &end,
            read: &missing,
            earlier: &[],
            keeping: Some(&keeping),
            policy: &policy(),
        });

        assert_eq!(verdict, PlanVerdict::Accept, "{end:?}");
    }
}

#[test]
fn a_role_outside_the_plan_roles_is_never_sent_back() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let keeping = keeping(0, PlanStage::Open);

    for role in [Role::Worker, Role::Reviewer] {
        let verdict = decide_plan(PlanFacts {
            role,
            end: &end,
            read: &missing,
            earlier: &[],
            keeping: Some(&keeping),
            policy: &policy(),
        });

        assert_eq!(verdict, PlanVerdict::Accept, "{role}");
    }
}

#[test]
fn a_task_created_before_plans_is_never_sent_back() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;

    let verdict = decide_plan(PlanFacts {
        role: Role::Solo,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: None,
        policy: &policy(),
    });

    assert_eq!(verdict, PlanVerdict::Accept);
}

#[test]
fn a_limit_of_zero_never_sends_a_run_back() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let keeping = keeping(0, PlanStage::Open);
    let policy = policy_of("[plan]\nbounces = 0\n");

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&keeping),
        policy: &policy,
    });

    assert_eq!(verdict, PlanVerdict::Accept);
}

#[test]
fn a_released_plan_is_never_sent_back_and_a_clean_one_is_accepted() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let keeping = keeping(5, PlanStage::Released);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&keeping),
        policy: &policy(),
    });

    assert_eq!(verdict, PlanVerdict::Accept);
}

#[test]
fn each_fault_of_a_plan_goes_back_with_its_own_reason() {
    let end = ended(RunOutcome::Done);
    let keeping = keeping(0, PlanStage::Open);
    let before = plan("1. Work\n[x] 1.1 Write it\n[ ] 1.2 Check it\n");
    let after = read("1. Work\n[x] 1.1 Write it\n");
    let unfinished = read(IN_HAND);
    let unreadable = read(BAD_MARK);

    let cases: [(PlanRead, Option<Plan>, PlanReason); 4] = [
        (PlanRead::Missing, None, PlanReason::Missing),
        (
            unreadable,
            None,
            PlanReason::Unreadable {
                line: Some(2.try_into().expect("a line")),
                detail: "line 2: malformed step line".to_owned(),
            },
        ),
        (
            unfinished,
            None,
            PlanReason::Unfinished {
                steps: vec![item("1.1"), item("1.2")],
            },
        ),
        (
            after,
            Some(before),
            PlanReason::LostStep {
                steps: vec![item("1.2")],
            },
        ),
    ];

    for (read, previous, reason) in cases {
        let verdict = decide_plan(PlanFacts {
            role: Role::Member,
            end: &end,
            read: &read,
            earlier: previous.as_slice(),
            keeping: Some(&keeping),
            policy: &policy(),
        });

        assert_eq!(verdict, PlanVerdict::SendBack(reason), "{read:?}");
    }
}

#[test]
fn an_unfinished_plan_names_every_step_to_do_or_in_hand_in_its_order() {
    let end = ended(RunOutcome::Done);
    let read = read("1. Work\n[x] 1.1 Done\n[ ] 1.2 To do\n2. More\n[>] 2.1 In hand\n[ ] 2.2 Later\n");
    let keeping = keeping(0, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &read,
        earlier: &[],
        keeping: Some(&keeping),
        policy: &policy(),
    });

    let steps = vec![item("1.2"), item("2.1"), item("2.2")];
    assert_eq!(verdict, PlanVerdict::SendBack(PlanReason::Unfinished { steps }));
}

#[test]
fn an_unreadable_plan_with_a_fault_of_the_whole_text_names_no_line() {
    let end = ended(RunOutcome::Done);
    let empty = parse_plan("  \n\n").expect_err("the plan is empty");
    let read = PlanRead::unreadable(&empty);
    let keeping = keeping(0, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &read,
        earlier: &[],
        keeping: Some(&keeping),
        policy: &policy(),
    });

    assert_eq!(
        verdict,
        PlanVerdict::SendBack(PlanReason::Unreadable {
            line: None,
            detail: "the plan is empty".to_owned(),
        })
    );
}

#[test]
fn a_lost_step_is_reported_before_a_step_still_to_do() {
    let end = ended(RunOutcome::Done);
    let previous = plan("1. Work\n[x] 1.1 Write it\n[-] 1.2 Skip it\n    Not needed.\n");
    let now = read("1. Work\n[ ] 1.1 Write it\n[>] 1.3 Check it\n");
    let keeping = keeping(0, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &now,
        earlier: std::slice::from_ref(&previous),
        keeping: Some(&keeping),
        policy: &policy(),
    });

    assert_eq!(
        verdict,
        PlanVerdict::SendBack(PlanReason::LostStep {
            steps: vec![item("1.2")]
        })
    );
}

#[test]
fn after_the_limit_the_human_is_asked_once_and_not_again() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let open = keeping(3, PlanStage::Open);
    let asked = keeping(
        3,
        PlanStage::Asked {
            question: 2.try_into().expect("a number"),
        },
    );

    let first = decide_plan(PlanFacts {
        role: Role::Coordinator,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&open),
        policy: &policy(),
    });
    let again = decide_plan(PlanFacts {
        role: Role::Coordinator,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&asked),
        policy: &policy(),
    });

    assert_eq!(first, PlanVerdict::AskHuman(PlanReason::Missing));
    assert_eq!(again, PlanVerdict::AskHuman(PlanReason::Missing));
}

#[test]
fn a_send_back_the_human_granted_raises_the_limit() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let mut member = Member::new(task(1), normal("codex-1"));
    member.send_back(PlanReason::Missing);
    member.send_back(PlanReason::Missing);
    member.send_back(PlanReason::Missing);
    member.grant_another_send_back();
    let granted = member.plan().cloned().expect("the member keeps its plan");

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&granted),
        policy: &policy(),
    });

    assert_eq!(verdict, PlanVerdict::SendBack(PlanReason::Missing));
}

#[test]
fn the_plan_roles_the_file_names_are_the_ones_sent_back() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let keeping = keeping(0, PlanStage::Open);
    let policy = policy_of("[plan]\nroles = [\"coordinator\"]\n");

    let coordinator = decide_plan(PlanFacts {
        role: Role::Coordinator,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&keeping),
        policy: &policy,
    });
    let member = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&keeping),
        policy: &policy,
    });

    assert_eq!(coordinator, PlanVerdict::SendBack(PlanReason::Missing));
    assert_eq!(member, PlanVerdict::Accept);
}

#[test]
fn the_last_send_back_before_the_limit_still_goes_back() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let last = keeping(2, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Solo,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&last),
        policy: &policy(),
    });

    assert_eq!(verdict, PlanVerdict::SendBack(PlanReason::Missing));
}

#[test]
fn a_step_lost_by_a_version_already_sent_back_is_still_lost_when_the_same_done_comes_again() {
    let end = ended(RunOutcome::Done);
    let first = plan("Fix it — zażółć.\n\n1. Work\n[x] 1.1 Find it\n[ ] 1.2 Fix it\n");
    let lost = plan("Fix it — zażółć.\n\n1. Work\n[x] 1.1 Find it\n");
    let again = read("Fix it — zażółć.\n\n1. Work\n[x] 1.1 Find it\n");
    let sent_back = keeping(1, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Solo,
        end: &end,
        read: &again,
        earlier: &[first, lost],
        keeping: Some(&sent_back),
        policy: &policy(),
    });

    assert_eq!(
        verdict,
        PlanVerdict::SendBack(PlanReason::LostStep {
            steps: vec![item("1.2")]
        })
    );
}

#[test]
fn a_step_of_any_earlier_version_is_lost_once_each_in_the_order_it_first_appeared() {
    let end = ended(RunOutcome::Done);
    let first = plan("1. Work\n[x] 1.1 Find it\n[ ] 1.2 Fix it\n");
    let second = plan("1. Work\n[x] 1.1 Find it\n[ ] 1.2 Fix it\n[ ] 1.3 Test it\n");
    let third = plan("1. Work\n[x] 1.1 Find it\n[ ] 1.3 Test it\n");
    let now = read("1. Work\n[x] 1.1 Find it\n");
    let sent_back = keeping(1, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &now,
        earlier: &[first, second, third],
        keeping: Some(&sent_back),
        policy: &policy(),
    });

    assert_eq!(
        verdict,
        PlanVerdict::SendBack(PlanReason::LostStep {
            steps: vec![item("1.2"), item("1.3")]
        })
    );
}

#[test]
fn a_coordinators_done_ends_a_turn_while_an_item_waits_or_is_with_a_member_and_the_work_otherwise() {
    use crate::state::{Completion, ItemPhase};

    let pending = ItemPhase::Pending;
    let with_member = ItemPhase::InProgress {
        assignee: "claude-1".parse().expect("an agent"),
        branch: "agents/claude-1/task-20261111-153001-k3x9-1.1"
            .parse()
            .expect("a branch"),
    };
    let done = ItemPhase::Done {
        completion: Completion::Listed,
    };
    let cases: &[(Role, &[&ItemPhase], DoneEnds)] = &[
        (Role::Coordinator, &[], DoneEnds::Work),
        (Role::Coordinator, &[&done], DoneEnds::Work),
        (Role::Coordinator, &[&done, &pending], DoneEnds::Turn),
        (Role::Coordinator, &[&with_member, &done], DoneEnds::Turn),
        (Role::Member, &[&pending, &with_member], DoneEnds::Work),
        (Role::Solo, &[&pending], DoneEnds::Work),
    ];

    for (role, phases, expected) in cases {
        assert_eq!(
            done_ends(*role, phases.iter().copied()),
            *expected,
            "{role:?} {phases:?}"
        );
    }
}

#[test]
fn an_item_whose_member_finished_it_is_the_coordinators_and_its_done_ends_the_work() {
    use crate::state::ItemPhase;

    let with = |name: &str| ItemPhase::InProgress {
        assignee: name.parse().expect("an agent"),
        branch: format!("agents/{name}/task-20261111-153001-k3x9-1.1")
            .parse()
            .expect("a branch"),
    };
    let finished = with("claude-1");
    let working = with("claude-2");
    let works = |agent: &crate::ids::AgentName| agent.as_str() == "claude-2";
    let cases: &[(Role, &[&ItemPhase], DoneEnds)] = &[
        (Role::Coordinator, &[&finished], DoneEnds::Work),
        (Role::Coordinator, &[&finished, &working], DoneEnds::Turn),
        (Role::Coordinator, &[&finished, &ItemPhase::Pending], DoneEnds::Turn),
        (Role::Member, &[&working], DoneEnds::Work),
    ];

    for (role, phases, expected) in cases {
        assert_eq!(
            done_ends_with(*role, phases.iter().copied(), works),
            *expected,
            "{role:?} {phases:?}"
        );
    }
}

#[test]
fn a_step_mismatch_sends_a_done_run_back_below_the_limit() {
    let end = ended(RunOutcome::Done);
    let read = read(DONE);
    let keeping = keeping(0, PlanStage::Open);
    let mismatch = PlanReason::Mismatch {
        step: item("1.1"),
        title: "First step".to_owned(),
        check: Some("cargo test".to_owned()),
        reason: Some("check failed with exit code 1".to_owned()),
        tail: "error in test".to_owned(),
    };

    let verdict = decide_plan_with_mismatch(
        PlanFacts {
            role: Role::Solo,
            end: &end,
            read: &read,
            earlier: &[],
            keeping: Some(&keeping),
            policy: &policy(),
        },
        Some(mismatch.clone()),
    );

    assert_eq!(verdict, PlanVerdict::SendBack(mismatch));
}

#[test]
fn a_step_mismatch_asks_the_human_when_the_limit_is_reached() {
    let end = ended(RunOutcome::Done);
    let read = read(DONE);
    let keeping = keeping(3, PlanStage::Open);
    let mismatch = PlanReason::Mismatch {
        step: item("1.1"),
        title: "First step".to_owned(),
        check: Some("cargo test".to_owned()),
        reason: Some("check failed with exit code 1".to_owned()),
        tail: "error in test".to_owned(),
    };

    let verdict = decide_plan_with_mismatch(
        PlanFacts {
            role: Role::Solo,
            end: &end,
            read: &read,
            earlier: &[],
            keeping: Some(&keeping),
            policy: &policy(),
        },
        Some(mismatch.clone()),
    );

    assert_eq!(verdict, PlanVerdict::AskHuman(mismatch));
}

#[test]
fn a_step_mismatch_does_not_bounce_for_failed_run_or_unplanned_role_or_legacy() {
    let read = read(DONE);
    let open_keeping = keeping(0, PlanStage::Open);
    let mismatch = PlanReason::Mismatch {
        step: item("1.1"),
        title: "First step".to_owned(),
        check: Some("cargo test".to_owned()),
        reason: Some("check failed with exit code 1".to_owned()),
        tail: "error in test".to_owned(),
    };

    // Failed run does not bounce for mismatch
    let end_failed = ended(RunOutcome::Failed);
    assert_eq!(
        decide_plan_with_mismatch(
            PlanFacts {
                role: Role::Solo,
                end: &end_failed,
                read: &read,
                earlier: &[],
                keeping: Some(&open_keeping),
                policy: &policy(),
            },
            Some(mismatch.clone()),
        ),
        PlanVerdict::Accept
    );

    // Reviewer role does not bounce
    let end_done = ended(RunOutcome::Done);
    assert_eq!(
        decide_plan_with_mismatch(
            PlanFacts {
                role: Role::Reviewer,
                end: &end_done,
                read: &read,
                earlier: &[],
                keeping: Some(&open_keeping),
                policy: &policy(),
            },
            Some(mismatch.clone()),
        ),
        PlanVerdict::Accept
    );

    // Legacy task (no keeping) does not bounce
    assert_eq!(
        decide_plan_with_mismatch(
            PlanFacts {
                role: Role::Solo,
                end: &end_done,
                read: &read,
                earlier: &[],
                keeping: None,
                policy: &policy(),
            },
            Some(mismatch.clone()),
        ),
        PlanVerdict::Accept
    );

    // Released plan does not bounce
    let released = keeping(0, PlanStage::Released);
    assert_eq!(
        decide_plan_with_mismatch(
            PlanFacts {
                role: Role::Solo,
                end: &end_done,
                read: &read,
                earlier: &[],
                keeping: Some(&released),
                policy: &policy(),
            },
            Some(mismatch.clone()),
        ),
        PlanVerdict::Accept
    );

    // bounces = 0 does not bounce
    let zero_policy = policy_of("[plan]\nbounces = 0\n");
    assert_eq!(
        decide_plan_with_mismatch(
            PlanFacts {
                role: Role::Solo,
                end: &end_done,
                read: &read,
                earlier: &[],
                keeping: Some(&open_keeping),
                policy: &zero_policy,
            },
            Some(mismatch),
        ),
        PlanVerdict::Accept
    );
}

fn sample_mismatch() -> PlanReason {
    PlanReason::Mismatch {
        step: item("1.1"),
        title: "Write it".to_owned(),
        check: Some("cargo test".to_owned()),
        reason: Some("check failed with exit code 1".to_owned()),
        tail: "failures:\n    test_it".to_owned(),
    }
}

fn sample_combined(fault: PlanFault) -> PlanReason {
    PlanReason::fault_and_mismatch(
        fault,
        StepMismatch {
            step: item("1.1"),
            title: "Write it".to_owned(),
            check: Some("cargo test".to_owned()),
            reason: Some("check failed with exit code 1".to_owned()),
            tail: "failures:\n    test_it".to_owned(),
        },
    )
}

#[test]
fn decide_plan_with_mismatch_table() {
    let clean = read(DONE);
    let unfinished = read("1. Work\n[x] 1.1 Write it\n[ ] 1.2 Check it\n");
    let prev_1_3 = [plan("1. Work\n[x] 1.1 Write it\n[ ] 1.3 Document it\n")];
    let lost = read("1. Work\n[x] 1.1 Write it\n");
    let def_policy = policy();
    let zero_policy = policy_of("[plan]\nbounces = 0\n");
    let k0 = keeping(0, PlanStage::Open);
    let k2 = keeping(2, PlanStage::Open);
    let k3 = keeping(3, PlanStage::Open);
    let k4 = keeping(4, PlanStage::Open);
    let pre_judging = PlanKeeping::default();
    let done = ended(RunOutcome::Done);
    let sleeping = ended(RunOutcome::Sleeping);
    let failed = ended(RunOutcome::Failed);
    let facts = |role, end, read, earlier, keeping, policy| PlanFacts {
        role,
        end,
        read,
        earlier,
        keeping,
        policy,
    };

    let rows: &[(&str, PlanFacts<'_>, PlanVerdict)] = &[
        (
            "below bounces",
            facts(Role::Member, &done, &clean, &[], Some(&k2), &def_policy),
            PlanVerdict::SendBack(sample_mismatch()),
        ),
        (
            "at bounces",
            facts(Role::Member, &done, &clean, &[], Some(&k3), &def_policy),
            PlanVerdict::AskHuman(sample_mismatch()),
        ),
        (
            "above bounces",
            facts(Role::Member, &done, &clean, &[], Some(&k4), &def_policy),
            PlanVerdict::AskHuman(sample_mismatch()),
        ),
        (
            "bounces 0",
            facts(Role::Member, &done, &clean, &[], Some(&k0), &zero_policy),
            PlanVerdict::Accept,
        ),
        (
            "status SLEEPING",
            facts(Role::Member, &sleeping, &clean, &[], Some(&k0), &def_policy),
            PlanVerdict::Accept,
        ),
        (
            "status FAILED",
            facts(Role::Member, &failed, &clean, &[], Some(&k0), &def_policy),
            PlanVerdict::Accept,
        ),
        (
            "excluded role",
            facts(Role::Worker, &done, &clean, &[], Some(&k0), &def_policy),
            PlanVerdict::Accept,
        ),
        (
            "legacy task",
            facts(Role::Solo, &done, &clean, &[], None, &def_policy),
            PlanVerdict::Accept,
        ),
        (
            "task older than first judging version (keeping present without judging marker)",
            facts(Role::Solo, &done, &clean, &[], Some(&pre_judging), &def_policy),
            PlanVerdict::Accept,
        ),
        (
            "mismatch with unfinished step (one bounce, both named)",
            facts(Role::Member, &done, &unfinished, &[], Some(&k0), &def_policy),
            PlanVerdict::SendBack(sample_combined(PlanFault::Unfinished {
                steps: vec![item("1.2")],
            })),
        ),
        (
            "mismatch with lost step at bounce limit (both named)",
            facts(Role::Coordinator, &done, &lost, &prev_1_3, Some(&k3), &def_policy),
            PlanVerdict::AskHuman(sample_combined(PlanFault::LostStep {
                steps: vec![item("1.3")],
            })),
        ),
    ];

    for (name, row_facts, expected) in rows {
        let actual = decide_plan_with_mismatch(*row_facts, Some(sample_mismatch()));
        assert_eq!(&actual, expected, "row: {name}");
    }
}

/// A step restored to its original title after a send-back that renamed it is not considered renamed.
///
/// v1: 1.1 Find it → v2: 1.1 Look around (sent back) → now: [x] 1.1 Find it → Accept
#[test]
fn a_step_restored_to_its_first_title_after_a_send_back_is_not_renamed() {
    let end = ended(RunOutcome::Done);
    let v1 = plan("1. Work\n[ ] 1.1 Find it\n");
    let v2 = plan("1. Work\n[ ] 1.1 Look around\n");
    let now = read("1. Work\n[x] 1.1 Find it\n");
    let sent_back = keeping(1, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &now,
        earlier: &[v1, v2],
        keeping: Some(&sent_back),
        policy: &policy(),
    });

    // The step is done and not renamed: Accept.
    assert_eq!(verdict, PlanVerdict::Accept);
}

/// A title no earlier version had for that ID is renamed and reported as a lost step.
///
/// v1: 1.1 Find it → now: 1.1 Something else → `LostStep` [1.1]
#[test]
fn a_title_no_earlier_version_had_is_renamed() {
    let end = ended(RunOutcome::Done);
    let v1 = plan("1. Work\n[ ] 1.1 Find it\n");
    let now = read("1. Work\n[ ] 1.1 Something else\n");
    let sent_back = keeping(1, PlanStage::Open);

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &now,
        earlier: &[v1],
        keeping: Some(&sent_back),
        policy: &policy(),
    });

    assert_eq!(
        verdict,
        PlanVerdict::SendBack(PlanReason::LostStep {
            steps: vec![item("1.1")]
        })
    );
}

/// A step whose title is the same as in every earlier version is not renamed.
///
/// v1: A, v2: A, now: A → Accept
#[test]
fn the_title_of_the_newest_version_is_not_renamed() {
    let end = ended(RunOutcome::Done);
    let v1 = plan("1. Work\n[ ] 1.1 A\n");
    let v2 = plan("1. Work\n[ ] 1.1 A\n");
    let now = read("1. Work\n[x] 1.1 A\n");
    let keeping = PlanKeeping::default();

    let verdict = decide_plan(PlanFacts {
        role: Role::Member,
        end: &end,
        read: &now,
        earlier: &[v1, v2],
        keeping: Some(&keeping),
        policy: &policy(),
    });

    assert_eq!(verdict, PlanVerdict::Accept);
}

// ---- a run of another item closes the plan keeping ----------------------------------------------------------------

/// The scope of a whole item `text`, or of part `part` (zero-based) of it when one is given.
fn scope(text: &str, part: Option<usize>) -> PlanScope {
    PlanScope {
        item: Some(item(text)),
        part: part.map(|position| PartKey::at_position(position).expect("a part")),
    }
}

#[test]
fn another_item_is_true_for_a_members_next_item() {
    assert!(another_item(&[scope("1.1", None)], &[scope("1.2", None)]));
}

#[test]
fn another_item_is_true_for_the_next_part_of_a_split() {
    assert!(another_item(&[scope("4.1", Some(0))], &[scope("4.1", Some(1))]));
}

#[test]
fn another_item_is_false_for_the_same_round() {
    assert!(!another_item(&[scope("1.1", None)], &[scope("1.1", None)]));
}

#[test]
fn another_item_is_false_for_a_coordinators_growing_rounds() {
    assert!(!another_item(
        &[scope("1.1", None)],
        &[scope("1.1", None), scope("7.1", None)]
    ));
}

#[test]
fn another_item_is_false_when_rounds_shrink() {
    assert!(!another_item(
        &[scope("1.1", None), scope("2.1", None)],
        &[scope("2.1", None)]
    ));
}

#[test]
fn another_item_is_false_for_a_first_or_legacy_run() {
    assert!(!another_item(&[], &[scope("1.1", None)]));
}

#[test]
fn another_item_is_false_for_a_run_without_rounds() {
    assert!(!another_item(&[scope("1.1", None)], &[]));
}

#[test]
fn another_item_is_false_for_an_itemless_list() {
    let itemless = PlanScope { item: None, part: None };
    assert!(!another_item(&[itemless], &[itemless]));
}

/// What a task keeps after `sent_back` send-backs and then the run's `DONE` is accepted, when `accepted` is set.
fn keeping_after_accept(sent_back: u32, accepted: bool) -> PlanKeeping {
    let mut member = Member::new(task(1), normal("codex-1"));
    for _ in 0..sent_back {
        member.send_back(PlanReason::Missing);
    }
    if accepted {
        member.accept_plan();
    }
    member.plan().cloned().expect("the member keeps its plan")
}

#[test]
fn an_accepted_plan_is_sent_back_again_although_its_stored_count_reached_the_limit() {
    let end = ended(RunOutcome::Done);
    let missing = PlanRead::Missing;
    let accepted = keeping_after_accept(3, true);
    let unaccepted = keeping_after_accept(3, false);

    let sent = decide_plan(PlanFacts {
        role: Role::Coordinator,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&accepted),
        policy: &policy(),
    });
    let asked = decide_plan(PlanFacts {
        role: Role::Coordinator,
        end: &end,
        read: &missing,
        earlier: &[],
        keeping: Some(&unaccepted),
        policy: &policy(),
    });

    assert_eq!(sent, PlanVerdict::SendBack(PlanReason::Missing));
    assert_eq!(asked, PlanVerdict::AskHuman(PlanReason::Missing));
}

#[test]
fn a_lost_step_keeps_the_title_the_last_version_that_had_it_gave_it() {
    let first = plan("1. Work\n[x] 1.1 Write it\n[ ] 1.2 Check it\n[ ] 1.3 Polish it\n");
    let second = plan("1. Work\n[x] 1.1 Write it\n[>] 1.2 Check it again — zażółć\n");
    let reason = PlanReason::LostStep {
        steps: vec![item("1.3"), item("1.2"), item("1.9")],
    };

    assert_eq!(
        lost_titles(&[first, second], &reason),
        vec![
            LostTitle {
                id: item("1.3"),
                title: "Polish it".to_owned(),
            },
            LostTitle {
                id: item("1.2"),
                title: "Check it again — zażółć".to_owned(),
            },
        ]
    );
}

#[test]
fn a_lost_step_beside_a_failed_check_keeps_its_title_and_another_reason_keeps_none() {
    let earlier = [plan("1. Work\n[x] 1.1 Write it\n[ ] 1.2 Check it\n")];
    let lost = PlanReason::FaultAndMismatch {
        fault: PlanFault::LostStep {
            steps: vec![item("1.2")],
        },
        mismatch: StepMismatch {
            step: item("1.1"),
            title: "Write it".to_owned(),
            check: Some("false".to_owned()),
            reason: None,
            tail: String::new(),
        },
    };

    assert_eq!(
        lost_titles(&earlier, &lost),
        vec![LostTitle {
            id: item("1.2"),
            title: "Check it".to_owned(),
        }]
    );
    assert_eq!(
        lost_titles(
            &earlier,
            &PlanReason::Unfinished {
                steps: vec![item("1.2")]
            }
        ),
        vec![]
    );
}
