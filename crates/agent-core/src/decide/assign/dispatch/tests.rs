//! Decisions distinguish missing capability from unavailable qualified crew.

use super::*;
use crate::decide::part::Candidate;
use crate::decide::replacement::ReplacementMode;
use crate::state::fixtures::{at, inv, member, normal, task, team_id};
use crate::state::{Crew, MergeMode, TaskListText, TeamMembers};
use crate::status::TaskStatus;

#[test]
fn ready_items_use_members_before_the_only_fitting_coordinator_or_wait() {
    for (required, member_tier, coordinator_tier, busy, expected) in [
        ("normal", Tier::Normal, Tier::Investigator, false, "member"),
        ("worker", Tier::Normal, Tier::Investigator, false, "member"),
        ("investigator", Tier::Investigator, Tier::Investigator, false, "member"),
        ("investigator", Tier::Normal, Tier::Investigator, false, "coordinator"),
        ("investigator", Tier::Normal, Tier::Normal, false, "absent"),
        ("normal", Tier::Normal, Tier::Investigator, true, "busy"),
    ] {
        let participant = |tier, name| match tier {
            Tier::Investigator => inv(name),
            Tier::Normal => normal(name),
            Tier::Worker => crate::state::fixtures::worker(name),
        };
        let mut team = Team::new(
            team_id(1),
            "example".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(format!("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: {required}\n")).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(1, participant(coordinator_tier, "lead")),
                members: vec![member(2, participant(member_tier, "member"))],
                workers: vec![],
            })
            .unwrap(),
        );
        if busy {
            team.find_mut(&task(2))
                .unwrap()
                .1
                .transition(TaskStatus::Running)
                .unwrap();
        }
        let item = "1.1".parse().unwrap();
        let chosen = dispatch(&team);
        let wanted = match expected {
            "member" => Dispatch {
                assigned: vec![(item, participant(member_tier, "member"))],
                waiting: vec![],
            },
            "coordinator" => Dispatch {
                assigned: vec![(item, participant(coordinator_tier, "lead"))],
                waiting: vec![],
            },
            "absent" | "busy" => Dispatch {
                assigned: vec![],
                waiting: vec![Waiting {
                    item,
                    required: required.parse().unwrap(),
                    reason: if expected == "absent" {
                        WaitReason::Absent
                    } else {
                        WaitReason::Busy
                    },
                }],
            },
            _ => panic!("known case"),
        };
        assert_eq!(chosen, wanted, "{required}, {member_tier}, {coordinator_tier}, {busy}");
    }
}

#[test]
fn first_split_part_requeues_an_underqualified_parent_assignee() {
    use crate::state::fixtures::{drive, round_id, team};
    use crate::state::{ItemPhase, PhaseKind};
    let item = "1.2".parse().unwrap();
    let mut found = team(1);
    found.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut found, "1.2", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.2", "parts": [
            {"title":"First", "delivers":"First document", "checks":"Read it", "depends_on":[], "tier":"investigator"},
            {"title":"Second", "delivers":"Second document", "checks":"Read it", "depends_on":["a"]}
        ]
    }))
    .unwrap();
    found.activate_split(plan).unwrap();
    assert_eq!(required_tier(&found, item), Tier::Investigator);
    assert_eq!(underqualified(&found), vec![item]);
    found.advance_item(item, ItemPhase::Pending).unwrap();
    assert_eq!(underqualified(&found), vec![]);
    assert_eq!(dispatch(&found).assigned, vec![(item, inv("inv-opus"))]);
}

#[test]
fn coordinator_takeover_respects_the_work_requirement_rather_than_the_failed_agents_tier() {
    for (required, coordinator_tier, expected) in [
        ("normal", Tier::Normal, true),
        ("normal", Tier::Investigator, true),
        ("investigator", Tier::Normal, false),
        ("investigator", Tier::Investigator, true),
    ] {
        let coordinator = match coordinator_tier {
            Tier::Normal => normal("lead"),
            Tier::Investigator => inv("lead"),
            Tier::Worker => panic!("a worker cannot coordinate"),
        };
        let mut team = Team::new(
            team_id(1),
            "example".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(format!("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: {required}\n")).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(1, coordinator),
                members: vec![member(2, inv("member"))],
                workers: vec![],
            })
            .unwrap(),
        );
        team.open_round(crate::state::fixtures::round_id(1), Some("1.1".parse().unwrap()), at(1))
            .unwrap();
        team.advance_item(
            "1.1".parse().unwrap(),
            crate::state::ItemPhase::InProgress {
                assignee: "member".parse().unwrap(),
                branch: "agents/member/work".parse().unwrap(),
            },
        )
        .unwrap();
        assert_eq!(
            coordinator_can_take_over(&team, team.find(&task(2)).unwrap().1),
            expected,
            "{required}, {coordinator_tier}"
        );
    }
}

#[test]
fn review_fixes_keep_a_qualified_lead_or_select_a_qualified_member() {
    for (required, member_tier, coordinator_tier, expected) in [
        ("normal", Tier::Normal, Tier::Investigator, Some("lead")),
        ("investigator", Tier::Investigator, Tier::Normal, Some("member")),
        ("investigator", Tier::Normal, Tier::Investigator, Some("lead")),
        ("investigator", Tier::Normal, Tier::Normal, None),
    ] {
        let participant = |tier, name| match tier {
            Tier::Investigator => inv(name),
            Tier::Normal => normal(name),
            Tier::Worker => crate::state::fixtures::worker(name),
        };
        let team = Team::new(
            team_id(1),
            "example".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(format!("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: {required}\n")).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(1, participant(coordinator_tier, "lead")),
                members: vec![member(2, participant(member_tier, "member"))],
                workers: vec![],
            })
            .unwrap(),
        );
        assert_eq!(
            fixer(&team, "1.1".parse().unwrap()).map(|member| member.agent().name()),
            expected,
            "{required}, {member_tier}, {coordinator_tier}"
        );
    }
}

#[test]
fn next_split_part_obeys_previous_member_replacement_and_lead_fallbacks() {
    use crate::state::NewRun;
    use crate::state::fixtures::{drive, round_id, run};
    use crate::state::{ItemPhase, PhaseKind, RoundEnd};

    let item = "1.1".parse().unwrap();
    let plan: crate::state::split::SplitPlan = serde_json::from_value(serde_json::json!({
        "parent": "1.1", "parts": [
            {"title":"First", "delivers":"First document", "checks":"Read it", "depends_on":[], "tier":"normal"},
            {"title":"Second", "delivers":"Second document", "checks":"Read it", "depends_on":["a"], "tier":"normal"}
        ]
    }))
    .unwrap();

    let mut team = Team::new(
        team_id(1),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".to_string()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, normal("lead")),
            members: vec![member(2, normal("member-1")), member(3, normal("member-2"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    team.activate_split(plan).unwrap();
    team.begin_run(
        &task(2),
        NewRun {
            id: run(1),
            at: at(2),
            session: None,
            rounds: vec![round_id(1)],
        },
    )
    .unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(40),
        )
        .unwrap();
    let ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(50),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(50), RoundEnd::Merged).unwrap();

    // member-1 is free, so part 2 should go to member-1
    assert_eq!(team.next_part(item).unwrap().0.to_string(), "1.1b");
    let dispatched = dispatch(&team);
    assert_eq!(dispatched.assigned, vec![(item, normal("member-1"))]);

    // member-1 is stopped -> part 2 goes to replacement member-2
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    let rep_2: AgentName = "member-2".parse().unwrap();
    let dispatched = dispatch_in_policy(&team, crate::decide::replacement::ReplacementMode::Auto, &[rep_2]);
    assert_eq!(dispatched.assigned, vec![(item, normal("member-2"))]);
}

#[test]
fn next_split_part_falls_back_to_qualified_lead_when_members_stopped() {
    use crate::state::NewRun;
    use crate::state::fixtures::{drive, round_id, run};
    use crate::state::{ItemPhase, PhaseKind, RoundEnd};

    let item = "1.1".parse().unwrap();
    let plan: crate::state::split::SplitPlan = serde_json::from_value(serde_json::json!({
        "parent": "1.1", "parts": [
            {"title":"First", "delivers":"First document", "checks":"Read it", "depends_on":[], "tier":"normal"},
            {"title":"Second", "delivers":"Second document", "checks":"Read it", "depends_on":["a"], "tier":"normal"}
        ]
    }))
    .unwrap();

    let mut team_lead = Team::new(
        team_id(2),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".to_string()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, normal("lead")),
            members: vec![member(2, normal("member-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team_lead.open_round(round_id(2), Some(item), at(1)).unwrap();
    drive(&mut team_lead, "1.1", PhaseKind::InProgress);
    team_lead.activate_split(plan).unwrap();
    team_lead
        .begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(2),
                session: None,
                rounds: vec![round_id(2)],
            },
        )
        .unwrap();
    let mut handle = team_lead.item_mut(item).unwrap();
    handle
        .advance(ItemPhase::InReview {
            pr: crate::state::fixtures::pr(2),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(40),
        )
        .unwrap();
    let ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(ItemPhase::Approved {
            pr: crate::state::fixtures::pr(2),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(2),
                at: at(50),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team_lead.close_round(&round_id(2), at(50), RoundEnd::Merged).unwrap();
    team_lead
        .find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    let dispatched = dispatch(&team_lead);
    assert_eq!(dispatched.assigned, vec![(item, normal("lead"))]);
}

#[test]
fn split_part_assigns_to_replacement_agent_after_task_handover() {
    use crate::state::NewRun;
    use crate::state::fixtures::{drive, round_id, run};
    use crate::state::{ItemPhase, PhaseKind, RoundEnd};

    let item = "1.1".parse().unwrap();
    let plan: crate::state::split::SplitPlan = serde_json::from_value(serde_json::json!({
        "parent": "1.1", "parts": [
            {"title":"First", "delivers":"First document", "checks":"Read it", "depends_on":[], "tier":"normal"},
            {"title":"Second", "delivers":"Second document", "checks":"Read it", "depends_on":["a"], "tier":"normal"}
        ]
    }))
    .unwrap();

    let mut team = Team::new(
        team_id(3),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".to_string()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, normal("lead")),
            members: vec![member(2, normal("member-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(3), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    team.activate_split(plan).unwrap();
    team.begin_run(
        &task(2),
        NewRun {
            id: run(3),
            at: at(2),
            session: None,
            rounds: vec![round_id(3)],
        },
    )
    .unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(ItemPhase::InReview {
            pr: crate::state::fixtures::pr(3),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(40),
        )
        .unwrap();
    let ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(ItemPhase::Approved {
            pr: crate::state::fixtures::pr(3),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(3),
                at: at(50),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(3), at(50), RoundEnd::Merged).unwrap();

    team.find_mut(&task(2))
        .unwrap()
        .1
        .held_task(normal("claude-rep"), at(55));

    assert_eq!(team.next_part(item).unwrap().0.to_string(), "1.1b");
    let dispatched = dispatch(&team);
    assert_eq!(dispatched.assigned, vec![(item, normal("claude-rep"))]);
}

#[test]
fn split_part_prefers_member_over_coordinator_when_both_participated_in_previous_round() {
    use crate::state::fixtures::{drive, round_id, run, team};
    use crate::state::{NewRun, PhaseKind, RoundEnd};
    let item = "1.2".parse().unwrap();
    let mut team = team(1);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.2", "parts": [
            {"title":"First", "delivers":"First document", "checks":"Read it", "depends_on":[]},
            {"title":"Second", "delivers":"Second document", "checks":"Read it", "depends_on":["a"]}
        ]
    }))
    .unwrap();
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.2", PhaseKind::InProgress);
    team.activate_split(plan).unwrap();
    // Coordinator (task 1) runs in round 1
    team.begin_run(
        &task(1),
        NewRun {
            id: run(1),
            at: at(2),
            session: None,
            rounds: vec![round_id(1)],
        },
    )
    .unwrap();
    // Member (task 2) also runs in round 1
    team.begin_run(
        &task(2),
        NewRun {
            id: run(2),
            at: at(3),
            session: None,
            rounds: vec![round_id(1)],
        },
    )
    .unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(crate::state::ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();
    assert_eq!(team.next_part(item).unwrap().0.to_string(), "1.2b");
    // Under ReplacementMode::Off, replacement is disabled: only the previous member gets the part
    let dispatched = dispatch_in_mode(&team, crate::decide::replacement::ReplacementMode::Off);
    assert_eq!(dispatched.assigned, vec![(item, normal("codex-1"))]);
}

#[test]
fn stopped_member_under_off_mode_waits_absent_and_enters_tier_waits() {
    use crate::state::fixtures::{at, drive, inv, member, normal, round_id, task, team_id};
    use crate::state::{Crew, ItemPhase, MergeMode, PhaseKind, RoundEnd, TaskListText, TeamMembers};

    let item = "1.1".parse().unwrap();
    let mut team = Team::new(
        team_id(1),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: normal\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("inv-lead")),
            members: vec![member(2, normal("claude-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.1",
        "parts": [
            {"title": "A", "delivers": "A", "checks": "A", "depends_on": []},
            {"title": "B", "delivers": "B", "checks": "B", "depends_on": ["a"]}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();

    // Now claude-1 stops:
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    // Under ReplacementMode::Off, replacement is disabled, and lead cannot take it:
    // It must return WaitReason::Absent, NEVER WaitReason::Busy:
    let dispatched = dispatch_in_mode(&team, crate::decide::replacement::ReplacementMode::Off);
    assert_eq!(dispatched.assigned, vec![]);
    assert_eq!(
        dispatched.waiting,
        vec![Waiting {
            item,
            required: Tier::Normal,
            reason: WaitReason::Absent,
        }]
    );
}

#[test]
fn configured_replacement_ordering_and_exclusion_is_respected() {
    use crate::state::fixtures::{at, drive, inv, member, normal, round_id, task, team_id};
    use crate::state::{Crew, ItemPhase, MergeMode, PhaseKind, RoundEnd, TaskListText, TeamMembers};

    let item = "1.1".parse().unwrap();
    let mut team = Team::new(
        team_id(1),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: normal\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("inv-lead")),
            members: vec![
                member(2, normal("claude-1")),
                member(3, normal("claude-2")),
                member(4, normal("claude-3")),
            ],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.1",
        "parts": [
            {"title": "A", "delivers": "A", "checks": "A", "depends_on": []},
            {"title": "B", "delivers": "B", "checks": "B", "depends_on": ["a"]}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();

    // Now claude-1 stops:
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    // With configured replacement ["claude-3", "claude-2"], claude-3 is chosen over claude-2:
    let rep_3: AgentName = "claude-3".parse().unwrap();
    let rep_2: AgentName = "claude-2".parse().unwrap();
    let dispatched = dispatch_in_policy(
        &team,
        crate::decide::replacement::ReplacementMode::Auto,
        &[rep_3.clone(), rep_2.clone()],
    );
    assert_eq!(dispatched.assigned, vec![(item, normal("claude-3"))]);

    // With configured replacement ["claude-2"], claude-3 is excluded:
    let dispatched_2 = dispatch_in_policy(
        &team,
        crate::decide::replacement::ReplacementMode::Auto,
        std::slice::from_ref(&rep_2),
    );
    assert_eq!(dispatched_2.assigned, vec![(item, normal("claude-2"))]);

    // With configured replacement ["claude-2", "claude-3"], claude-2 is chosen:
    let dispatched_ordered = dispatch_in_policy(
        &team,
        crate::decide::replacement::ReplacementMode::Auto,
        &[rep_2, rep_3],
    );
    assert_eq!(dispatched_ordered.assigned, vec![(item, normal("claude-2"))]);
}

#[test]
fn empty_replacement_list_goes_directly_to_lead() {
    use crate::state::fixtures::{at, drive, inv, member, normal, round_id, task, team_id};
    use crate::state::{Crew, ItemPhase, MergeMode, PhaseKind, RoundEnd, TaskListText, TeamMembers};

    let item = "1.1".parse().unwrap();
    let mut team = Team::new(
        team_id(10),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: normal\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("inv-lead")),
            members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.1",
        "parts": [
            {"title": "A", "delivers": "A", "checks": "A", "depends_on": []},
            {"title": "B", "delivers": "B", "checks": "B", "depends_on": ["a"]}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();

    // Member claude-1 stops:
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    // When configured replacements is empty [], auto must route directly to lead,
    // not pick other crew member claude-2:
    let dispatched = dispatch_in_policy(&team, crate::decide::replacement::ReplacementMode::Auto, &[]);
    assert_eq!(dispatched.assigned, vec![(item, inv("inv-lead"))]);
}

#[test]
fn outside_team_replacement_selected_when_configured() {
    use crate::state::fixtures::{at, drive, inv, member, normal, round_id, task, team_id};
    use crate::state::{Crew, ItemPhase, MergeMode, PhaseKind, RoundEnd, TaskListText, TeamMembers};

    let item = "1.1".parse().unwrap();
    let mut team = Team::new(
        team_id(11),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: normal\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("inv-lead")),
            members: vec![member(2, normal("claude-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.1",
        "parts": [
            {"title": "A", "delivers": "A", "checks": "A", "depends_on": []},
            {"title": "B", "delivers": "B", "checks": "B", "depends_on": ["a"]}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();

    // Member claude-1 stops:
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    // An outside-team participant "outside-agent" is configured in replacement.agents:
    let outside_rep: AgentName = "outside-agent".parse().unwrap();
    let participant = normal("outside-agent");
    let dispatched = dispatch_with_candidates(
        &team,
        crate::decide::replacement::ReplacementMode::Auto,
        &[outside_rep],
        &[crate::decide::part::Candidate::available(&participant)],
    );
    assert_eq!(dispatched.assigned, vec![(item, normal("outside-agent"))]);
}

#[test]
fn outside_replacement_uses_supplied_tier_and_availability() {
    use crate::state::fixtures::{at, drive, inv, member, normal, round_id, task, team_id};
    use crate::state::{Crew, ItemPhase, MergeMode, PhaseKind, RoundEnd, TaskListText, TeamMembers};

    let item = "1.1".parse().unwrap();
    let mut team = Team::new(
        team_id(11),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: normal\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("inv-lead")),
            members: vec![member(2, normal("claude-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.1",
        "parts": [
            {"title": "A", "delivers": "A", "checks": "A", "depends_on": []},
            {"title": "B", "delivers": "B", "checks": "B", "depends_on": ["a"]}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();

    // Member claude-1 stops:
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    for (agent, busy, expected) in [
        (
            Participant::Worker("outside-agent".parse().unwrap()),
            false,
            inv("inv-lead"),
        ),
        (normal("outside-agent"), false, normal("outside-agent")),
        (inv("outside-agent"), false, inv("outside-agent")),
        (normal("outside-agent"), true, inv("inv-lead")),
    ] {
        let candidate = Candidate {
            agent: &agent,
            status: TaskStatus::Waiting,
            handed_over: false,
            busy,
        };
        let dispatched = dispatch_with_candidates(
            &team,
            ReplacementMode::Auto,
            &["outside-agent".parse().unwrap()],
            &[candidate],
        );
        assert_eq!(dispatched.assigned, vec![(item, expected)], "{agent:?}, busy={busy}");
    }
}

/// A merged first part whose former member and lead cannot take the next part.
fn split_without_available_crew() -> Team {
    use crate::state::fixtures::{at, drive, inv, member, normal, round_id, task, team_id};
    use crate::state::{Crew, ItemPhase, MergeMode, PhaseKind, RoundEnd, TaskListText, TeamMembers};

    let item = "1.1".parse().unwrap();
    let mut team = Team::new(
        team_id(11),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\nTier: normal\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("inv-lead")),
            members: vec![member(2, normal("claude-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round_id(1), Some(item), at(1)).unwrap();
    drive(&mut team, "1.1", PhaseKind::InProgress);
    let plan = serde_json::from_value(serde_json::json!({
        "parent": "1.1",
        "parts": [
            {"title": "A", "delivers": "A", "checks": "A", "depends_on": []},
            {"title": "B", "delivers": "B", "checks": "B", "depends_on": ["a"]}
        ]
    }))
    .unwrap();
    team.activate_split(plan).unwrap();
    let mut handle = team.item_mut(item).unwrap();
    handle
        .advance(crate::state::ItemPhase::InReview {
            pr: crate::state::fixtures::pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    let reviewer = crate::state::fixtures::review("inv-codex", 21, crate::state::ReviewOutcome::Pending);
    handle.ask_reviews(vec![reviewer]).unwrap();
    handle
        .submit_review(
            &crate::state::fixtures::task(21),
            crate::status::ReviewVerdict::Approve,
            at(5),
        )
        .unwrap();
    let crate::state::ItemPhase::InReview { reviews, .. } = handle.phase().clone() else {
        panic!("in review")
    };
    handle
        .advance(crate::state::ItemPhase::Approved {
            pr: crate::state::fixtures::pr(1),
            reviews,
        })
        .unwrap();
    handle
        .advance(ItemPhase::Done {
            completion: crate::state::Completion::Merged {
                pr: crate::state::fixtures::pr(1),
                at: at(10),
                merged_head: None,
                merge_commit: None,
            },
        })
        .unwrap();
    team.close_round(&round_id(1), at(10), RoundEnd::Merged).unwrap();

    // Member claude-1 stops:
    team.find_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();

    team.find_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    team
}

#[test]
fn busy_configured_outside_replacement_waits_without_a_capability_question() {
    use crate::state::fixtures::normal;
    for (busy, configured, expected) in [(true, true, WaitReason::Busy), (true, false, WaitReason::Absent)] {
        let mut team = split_without_available_crew();
        let agent = normal("outside-agent");
        let names = if configured {
            vec!["outside-agent".parse().unwrap()]
        } else {
            vec![]
        };
        let candidates = [Candidate {
            agent: &agent,
            status: TaskStatus::Waiting,
            handed_over: false,
            busy,
        }];
        let result = dispatch_with_candidates(&team, ReplacementMode::Auto, &names, &candidates);
        assert_eq!(
            result,
            Dispatch {
                assigned: vec![],
                waiting: vec![Waiting {
                    item: "1.1".parse().unwrap(),
                    required: Tier::Normal,
                    reason: expected,
                }]
            }
        );
        let entered = team.refresh_tier_waits_with_candidates(ReplacementMode::Auto, &names, &candidates);
        let expected_waits = if expected == WaitReason::Absent {
            vec![("1.1".parse().unwrap(), Tier::Normal)]
        } else {
            vec![]
        };
        assert_eq!(entered, expected_waits);
    }
}

#[test]
fn split_reusable_task_covers_member_coordinator_recorded_holder_and_missing_history() {
    for (source, expected) in [
        ("member", Some("task-20261121-120002-spl1")),
        ("coordinator", Some("task-20261121-120001-spl1")),
        ("recorded", Some("task-20261121-120002-spl1")),
        ("missing", None),
    ] {
        let fixture = include_str!("../../../../tests/fixtures/state-before-split-delivery.json");
        let mut wire: serde_json::Value = serde_json::from_str(fixture).unwrap();
        if source == "coordinator" {
            let run = wire["teams"][0]["crew"]["members"][0]["runs"]
                .as_array_mut()
                .unwrap()
                .pop()
                .unwrap();
            wire["teams"][0]["crew"]["coordinator"]["runs"]
                .as_array_mut()
                .unwrap()
                .push(run);
        }
        if source == "recorded" || source == "missing" {
            wire["teams"][0]["crew"]["members"][0]["runs"] = serde_json::json!([]);
            wire["teams"][0]["crew"]["coordinator"]["runs"] = serde_json::json!([]);
        }
        if source == "recorded" {
            let round = wire["teams"][0]["rounds"][1]["id"].as_str().unwrap().to_owned();
            wire["teams"][0]["part_assignments"] = serde_json::json!({round: "claude-1"});
        }
        let state = crate::state::State::from_json(&serde_json::to_string(&wire).unwrap()).unwrap();
        let team = state.teams().first().unwrap();
        assert_eq!(
            reusable_split_member(team, "1.1".parse().unwrap()).map(|member| member.task().as_str()),
            expected,
            "{source}"
        );
    }
}

#[test]
fn outside_split_replacement_without_a_reusable_task_waits_for_the_human() {
    let fixture = include_str!("../../../../tests/fixtures/state-before-split-delivery.json");
    let mut wire: serde_json::Value = serde_json::from_str(fixture).unwrap();
    wire["teams"][0]["crew"]["members"][0]["runs"] = serde_json::json!([]);
    wire["teams"][0]["crew"]["coordinator"]["runs"] = serde_json::json!([]);
    wire["teams"][0]["crew"]["coordinator"]["status"] = serde_json::json!("stopped");
    let state = crate::state::State::from_json(&serde_json::to_string(&wire).unwrap()).unwrap();
    let team = state.teams().first().unwrap();
    let agent = inv("outside-agent");
    let candidates = [Candidate {
        agent: &agent,
        status: TaskStatus::Waiting,
        handed_over: false,
        busy: false,
    }];
    assert_eq!(
        dispatch_with_candidates(
            team,
            ReplacementMode::Auto,
            &["outside-agent".parse().unwrap()],
            &candidates
        ),
        Dispatch {
            assigned: vec![],
            waiting: vec![Waiting {
                item: "1.1".parse().unwrap(),
                required: Tier::Normal,
                reason: WaitReason::Absent
            }],
        }
    );
}

#[test]
fn refused_configured_outside_split_replacement_waits_until_available() {
    use crate::state::fixtures::normal;
    let team = split_without_available_crew();
    let agent = normal("outside-agent");
    let names = vec!["outside-agent".parse().unwrap()];
    let candidates = [Candidate {
        agent: &agent,
        status: TaskStatus::Waiting,
        handed_over: false,
        busy: false,
    }];
    assert_eq!(
        dispatch_refusing(&team, ReplacementMode::Auto, &names, &candidates, &names),
        Dispatch {
            assigned: vec![],
            waiting: vec![Waiting {
                item: "1.1".parse().unwrap(),
                required: Tier::Normal,
                reason: WaitReason::Busy,
            }],
        }
    );
    assert_eq!(
        dispatch_refusing(&team, ReplacementMode::Auto, &names, &candidates, &[])
            .assigned
            .len(),
        1
    );
}

/// A holder's PR keeps its durable task identifier even after an agent handover.
fn publication_team(mode: crate::config::PublicationMode, second: bool, lead_holds: bool) -> Team {
    let mut members = vec![member(2, normal("m1"))];
    if second {
        members.push(member(3, normal("m2")));
    }
    let mut team = Team::new(
        team_id(1),
        "example".parse().unwrap(),
        at(0),
        MergeMode::NoMerge,
        TaskListText::new("Brief.\n\n1. First\n[ ] 1.1 One\n[ ] 1.2 Next\n\n2. Parallel\n[ ] 2.1 Other\n".to_owned())
            .unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, inv("lead")),
            members,
            workers: vec![],
        })
        .unwrap(),
    );
    team.record_publication(mode);
    let holder = if lead_holds { "lead" } else { "m1" };
    let task_number = if lead_holds { 1 } else { 2 };
    let branch = format!("agents/{holder}/{}-1.1", task(task_number)).parse().unwrap();
    team.open_round(crate::state::fixtures::round_id(1), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    team.advance_item(
        "1.1".parse().unwrap(),
        ItemPhase::InProgress {
            assignee: holder.parse().unwrap(),
            branch,
        },
    )
    .unwrap();
    team
}

/// Moves an assigned item to review on its actual item branch.
fn publication_review(team: &mut Team) {
    let ItemPhase::InProgress { branch, .. } = team.item("1.1".parse().unwrap()).unwrap().phase() else {
        panic!("assigned")
    };
    let mut pr = crate::state::fixtures::pr(1);
    pr.branch = branch.clone();
    team.advance_item("1.1".parse().unwrap(), ItemPhase::InReview { pr, reviews: vec![] })
        .unwrap();
}

#[test]
fn per_item_review_holds_member_until_merge_and_integration_releases_it() {
    use crate::config::PublicationMode::{Integration, PerItem};
    for mode in [Integration, PerItem] {
        for second in [false, true] {
            let mut team = publication_team(mode, second, false);
            publication_review(&mut team);
            let expected = if mode == Integration {
                Dispatch {
                    assigned: vec![("2.1".parse().unwrap(), normal("m1"))],
                    waiting: vec![],
                }
            } else if second {
                Dispatch {
                    assigned: vec![("2.1".parse().unwrap(), normal("m2"))],
                    waiting: vec![],
                }
            } else {
                Dispatch {
                    assigned: vec![],
                    waiting: vec![Waiting {
                        item: "2.1".parse().unwrap(),
                        required: Tier::Normal,
                        reason: WaitReason::Busy,
                    }],
                }
            };
            assert_eq!(dispatch(&team), expected, "{mode:?}, second={second}");
        }
    }
}

#[test]
fn per_item_approved_predecessor_waits_for_merge_even_with_no_merge() {
    use crate::config::PublicationMode::{Integration, PerItem};
    for mode in [Integration, PerItem] {
        let mut team = publication_team(mode, true, false);
        publication_review(&mut team);
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        item.ask_reviews(vec![crate::state::fixtures::review(
            "reviewer",
            21,
            crate::state::ReviewOutcome::Pending,
        )])
        .unwrap();
        item.submit_review(&task(21), crate::status::ReviewVerdict::Approve, at(40))
            .unwrap();
        let ItemPhase::InReview { pr, reviews } = item.phase().clone() else {
            panic!("review")
        };
        item.advance(ItemPhase::Approved {
            pr: pr.clone(),
            reviews,
        })
        .unwrap();
        let decided = dispatch(&team);
        let expected = if mode == Integration {
            vec![
                ("1.2".parse().unwrap(), normal("m1")),
                ("2.1".parse().unwrap(), normal("m2")),
            ]
        } else {
            vec![("2.1".parse().unwrap(), normal("m2"))]
        };
        assert_eq!(decided.assigned, expected, "{mode:?}");
        team.advance_item(
            "1.1".parse().unwrap(),
            ItemPhase::Done {
                completion: crate::state::Completion::Merged {
                    pr,
                    at: at(50),
                    merged_head: None,
                    merge_commit: None,
                },
            },
        )
        .unwrap();
        assert_eq!(
            dispatch(&team).assigned,
            vec![
                ("1.2".parse().unwrap(), normal("m1")),
                ("2.1".parse().unwrap(), normal("m2"))
            ]
        );
    }
}

#[test]
fn per_item_review_fix_stays_with_holder_when_integration_uses_qualified_lead() {
    use crate::config::PublicationMode::{Integration, PerItem};
    for mode in [Integration, PerItem] {
        let mut team = publication_team(mode, false, false);
        publication_review(&mut team);
        assert_eq!(
            fixer(&team, "1.1".parse().unwrap()).map(crate::state::Member::task),
            Some(&task(if mode == PerItem { 2 } else { 1 })),
            "{mode:?}"
        );
    }
}

#[test]
fn per_item_review_holds_coordinator_when_integration_allows_another_item() {
    use crate::config::PublicationMode::{Integration, PerItem};
    for mode in [Integration, PerItem] {
        let mut team = publication_team(mode, false, true);
        team.find_mut(&task(2))
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
        publication_review(&mut team);
        let expected = if mode == PerItem {
            Dispatch {
                assigned: vec![],
                waiting: vec![Waiting {
                    item: "2.1".parse().unwrap(),
                    required: Tier::Normal,
                    reason: WaitReason::Busy,
                }],
            }
        } else {
            Dispatch {
                assigned: vec![("2.1".parse().unwrap(), inv("lead"))],
                waiting: vec![],
            }
        };
        assert_eq!(dispatch(&team), expected, "{mode:?}");
    }
}

#[test]
fn an_item_branch_names_its_task_whichever_agent_holds_it_and_no_other_task() {
    let held = task(2);
    let item: ItemId = "1.1".parse().unwrap();
    for agent in ["claude-1", "inv-opus"] {
        let branch: BranchName = item_branch_name(&agent.parse().unwrap(), &held, item).parse().unwrap();
        assert!(names_task(&branch, &held), "{branch}");
        assert!(!names_task(&branch, &task(3)), "{branch}");
    }
    let foreign: BranchName = "main".parse().unwrap();
    assert!(!names_task(&foreign, &held));
}
