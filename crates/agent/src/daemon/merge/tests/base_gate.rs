//! Gate fixes retain history positions while using their own request time and budget.

use super::*;

/// A real approved review followed by a failed base gate at 300 seconds.
fn gate_fix(ordinary_passes: u32) -> Team {
    let mut team = after_passes(in_review(), ordinary_passes);
    submit(&mut team, "1.1", 20, ReviewVerdict::Approve, 260);
    submit(&mut team, "1.1", 21, ReviewVerdict::Approve, 270);
    approve_round(&mut team);
    team.item_mut(item("1.1"))
        .unwrap()
        .start_base_gate_fix(
            "inv-opus".parse().unwrap(),
            "main".parse().unwrap(),
            agent_core::state::GateResult {
                head: "a".repeat(40).parse().unwrap(),
                finished_at: at(290),
                outcome: agent_core::state::GateOutcome::TimedOut,
                log: agent_core::config::AbsolutePath::try_from("/tmp/base-gate.log".to_owned()).unwrap(),
                check: None,
            },
            at(300),
        )
        .unwrap();
    team
}

#[test]
fn base_gate_fix_counts_history_positions_without_spending_review_fix_budget() {
    let mut team = gate_fix(1);
    assert_eq!(
        round_state(team.item(item("1.1")).unwrap()),
        Some(RoundState::MemberWork {
            stage: Stage::Fixing {
                pr: pr(7, &lead_branch()).number,
                pass: pass(2)
            },
        })
    );
    open(&mut team, "1.1", 7, &lead_branch());
    assert_eq!(
        round_state(team.item(item("1.1")).unwrap()),
        Some(RoundState::InReview {
            pr: pr(7, &lead_branch()).number,
            passes: 1,
            approvals: Vec::new(),
            changes: Vec::new(),
        })
    );
    ask(&mut team, "1.1", vec![pending("inv-codex", 20, 400)]);
    submit(&mut team, "1.1", 20, ReviewVerdict::RequestChanges, 410);
    assert_eq!(
        round_state(team.item(item("1.1")).unwrap()),
        Some(RoundState::AskingHuman {
            pr: pr(7, &lead_branch()).number,
            passes: 1
        })
    );
    assert_eq!(
        exhausted(&team),
        vec![Exhausted {
            pr: pr(7, &lead_branch()),
            items: vec![item("1.1")],
            passes: 1,
            requested_at: secs(410),
        }]
    );
}

#[test]
fn base_gate_fix_is_delivered_after_a_run_that_predates_its_gate_request() {
    let mut team = gate_fix(0);
    ran(&mut team, 1, 1, 280, 285);
    assert_eq!(fix_delivery(&team), Some(task(1)));
    go(&mut team, 1, &[TaskStatus::Queued]);
    ran(&mut team, 1, 2, 310, 320);
    assert_eq!(fix_delivery(&team), None);

    let mut progress = team.item_mut(item("1.1")).unwrap();
    progress.start_findings();
    *progress.findings_mut().unwrap() = agent_core::state::Findings::verifying(agent_core::config::ReviewCount::TWO);
    assert_eq!(fix_delivery(&team), None);
}

#[test]
fn base_gate_fix_publication_waits_for_done_after_the_gate_request() {
    let mut team = gate_fix(0);
    team.record_publication(agent_core::config::PublicationMode::PerItem);
    ran(&mut team, 1, 1, 280, 285);
    assert_eq!(crate::daemon::pr::plan_publications(&team).unwrap(), Vec::new());
    go(&mut team, 1, &[TaskStatus::Queued]);
    ran(&mut team, 1, 2, 310, 320);
    assert_eq!(
        crate::daemon::pr::plan_publications(&team).unwrap(),
        vec![crate::daemon::pr::Publication {
            head_branch: lead_branch().parse().unwrap(),
            publisher: task(1),
            publish: crate::daemon::pr::Publish::Update {
                pr: pr(7, &lead_branch()),
                fixing: vec![item("1.1")],
                joining: Vec::new(),
            },
        }]
    );
}
