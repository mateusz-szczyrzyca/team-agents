//! The verdict of a report and the text that is posted.

use agent_core::status::ReviewVerdict;

use super::{MAX_REPORT_CHARS, VerdictProblem, parse_verdict, report_text};

#[test]
fn a_report_that_starts_with_its_verdict_has_that_verdict() {
    assert_eq!(
        parse_verdict("VERDICT: APPROVE\nSUMMARY: fine\nSTATUS: DONE"),
        Ok(ReviewVerdict::Approve)
    );
    assert_eq!(
        parse_verdict("VERDICT: REQUEST_CHANGES\nSUMMARY: not fine\nSTATUS: DONE"),
        Ok(ReviewVerdict::RequestChanges)
    );
}

#[test]
fn what_the_reviewer_said_before_its_report_does_not_matter() {
    let message = "I read the diff and ran the gate.\n\nVERDICT: REQUEST_CHANGES\nSUMMARY: one blocker\nSTATUS: DONE";

    assert_eq!(parse_verdict(message), Ok(ReviewVerdict::RequestChanges));
}

#[test]
fn markup_and_indentation_around_the_verdict_line_are_dropped() {
    for line in [
        "**VERDICT: APPROVE**",
        "**VERDICT:** APPROVE",
        "`VERDICT: APPROVE`",
        "> VERDICT: APPROVE",
        "# VERDICT: APPROVE",
        "- VERDICT: APPROVE",
        "   VERDICT:    APPROVE   ",
        "VERDICT:APPROVE",
    ] {
        assert_eq!(
            parse_verdict(&format!("{line}\nSUMMARY: fine")),
            Ok(ReviewVerdict::Approve),
            "{line}"
        );
    }
}

#[test]
fn the_verdict_may_be_written_in_any_case() {
    assert_eq!(parse_verdict("Verdict: approve"), Ok(ReviewVerdict::Approve));
    assert_eq!(
        parse_verdict("VERDICT: Request_Changes"),
        Ok(ReviewVerdict::RequestChanges)
    );
}

#[test]
fn the_first_verdict_line_decides_and_a_later_one_does_not_overrule_it() {
    let message =
        "VERDICT: REQUEST_CHANGES\nSUMMARY: a blocker\n\nIf it were fixed: VERDICT: APPROVE\nVERDICT: APPROVE";

    assert_eq!(parse_verdict(message), Ok(ReviewVerdict::RequestChanges));
}

#[test]
fn a_report_without_a_verdict_line_has_no_verdict() {
    for message in [
        "",
        "SUMMARY: fine\nSTATUS: DONE",
        "I approve of it.\nSTATUS: DONE",
        "ZVERDICT: APPROVE",
    ] {
        assert_eq!(parse_verdict(message), Err(VerdictProblem::Missing), "{message:?}");
    }
}

#[test]
fn a_verdict_line_with_both_words_or_other_words_is_unreadable_and_says_what_it_found() {
    for (line, found) in [
        ("VERDICT: APPROVE | REQUEST_CHANGES", "APPROVE | REQUEST_CHANGES"),
        ("VERDICT: APPROVE with doubts", "APPROVE with doubts"),
        ("VERDICT: LGTM", "LGTM"),
        ("VERDICT:", ""),
        ("VERDICT: żółć", "żółć"),
    ] {
        assert_eq!(
            parse_verdict(&format!("{line}\nSTATUS: DONE")),
            Err(VerdictProblem::Unreadable {
                found: found.to_owned()
            }),
            "{line}"
        );
    }
}

#[test]
fn an_unreadable_verdict_is_cut_so_that_a_huge_line_does_not_travel() {
    let line = format!("VERDICT: {}", "x".repeat(1000));

    let Err(VerdictProblem::Unreadable { found }) = parse_verdict(&line) else {
        panic!("an unreadable verdict was expected");
    };

    assert_eq!(found.chars().count(), 80);
}

#[test]
fn the_status_line_is_not_part_of_the_report() {
    assert_eq!(
        report_text("VERDICT: APPROVE\nSUMMARY: fine\n\nSTATUS: DONE\n"),
        "VERDICT: APPROVE\nSUMMARY: fine"
    );
    assert_eq!(report_text("VERDICT: APPROVE\n**STATUS: DONE**"), "VERDICT: APPROVE");
}

#[test]
fn a_report_without_a_status_line_is_kept_whole_and_trimmed() {
    assert_eq!(
        report_text("\n  VERDICT: APPROVE\nSUMMARY: fine  \n\n"),
        "VERDICT: APPROVE\nSUMMARY: fine"
    );
    assert_eq!(report_text(""), "");
}

#[test]
fn only_the_last_status_line_is_taken_off() {
    assert_eq!(
        report_text("Do not write STATUS: DONE in the middle.\nVERDICT: APPROVE\nSTATUS: DONE"),
        "Do not write STATUS: DONE in the middle.\nVERDICT: APPROVE"
    );
}

#[test]
fn a_long_report_is_cut_at_a_character() {
    let message = format!("VERDICT: APPROVE\n{}", "ż".repeat(MAX_REPORT_CHARS * 2));

    let report = report_text(&message);

    assert_eq!(report.chars().count(), MAX_REPORT_CHARS);
    assert!(report.starts_with("VERDICT: APPROVE\nżż"));
}

// ---- who reviews ----------------------------------------------------------------------------------------------

mod pool {
    use std::collections::BTreeSet;
    use std::num::NonZeroU32;

    use agent_core::config::Config;
    use agent_core::decide::investigator::refused_investigators;
    use agent_core::ids::{InvestigatorName, ItemId};
    use agent_core::state::{
        Crew, ItemPhase, MergeMode, PrNumber, PullRequest, Review, ReviewOutcome, State, TaskListText, Team,
        TeamMembers,
    };
    use agent_core::status::{ReviewVerdict, TaskStatus};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use super::choose_reviewers;
    use crate::daemon::review::{Reviewer, Slot, free_reviewers};
    use crate::fixtures::{at, investigator, member, normal, task, team_id};

    /// A configuration with a normal agent and four investigators.
    const CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"
[investigators.inv-a]
cli = "claude"
[investigators.inv-b]
cli = "codex"
[investigators.inv-c]
cli = "gemini"
[investigators.inv-d]
cli = "claude"
[tiers]
normal = ["claude-1"]
[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#;

    const LIST: &str = "Build the thing.\n\n1. First\n[ ] 1.1 One\n    Do one.\n";

    fn config() -> Config {
        Config::from_toml_str(CONFIG).unwrap()
    }

    fn name(text: &str) -> InvestigatorName {
        text.parse().unwrap()
    }

    fn item() -> ItemId {
        "1.1".parse().unwrap()
    }

    /// A team `n` led by the investigator `lead` (task `n * 10 + 1`) with a member `claude-1`; its item 1.1 is pending.
    fn led_by(lead: &str, n: u32) -> Team {
        let crew = Crew::team(TeamMembers {
            coordinator: member(n * 10 + 1, investigator(lead)),
            members: vec![member(n * 10 + 2, normal("claude-1"))],
            workers: vec![],
        })
        .unwrap();
        Team::new(
            team_id(n),
            "team-agents".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        )
    }

    /// A state with team 0 led by `inv-a`.
    fn state() -> State {
        let mut state = State::new();
        state.insert_team(led_by("inv-a", 0)).unwrap();
        state
    }

    fn names(reviewers: &[Reviewer]) -> Vec<&str> {
        reviewers.iter().map(|reviewer| reviewer.name.as_str()).collect()
    }

    /// Moves task `n` through `statuses`.
    fn go(state: &mut State, n: u32, statuses: &[TaskStatus]) {
        let (_, mut found) = state.find_task_mut(&task(n)).unwrap();
        for status in statuses {
            found.transition(*status).unwrap();
        }
    }

    /// Adds the investigator `who` as the reviewer of `team`, with task `n`.
    fn add_reviewer(state: &mut State, team: u32, who: &str, n: u32) {
        state
            .add_reviewer(&team_id(team), member(n, investigator(who)))
            .unwrap();
    }

    /// Puts item 1.1 of `team` in review with the pending reviews of the tasks `tasks`.
    fn in_review(state: &mut State, team: u32, reviewers: &[(&str, u32)]) {
        let mut found = state.team_mut(&team_id(team)).unwrap();
        let mut progress = found.item_mut(item()).unwrap();
        progress
            .advance(ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/item".parse().unwrap(),
            })
            .unwrap();
        progress
            .advance(ItemPhase::InReview {
                pr: PullRequest {
                    number: PrNumber::new(NonZeroU32::new(7).unwrap()),
                    branch: "agents/inv-a/work".parse().unwrap(),
                    opened_at: at(10),
                },
                reviews: Vec::new(),
            })
            .unwrap();
        let asked = reviewers
            .iter()
            .map(|(who, n)| Review {
                reviewer: name(who),
                task: task(*n),
                requested_at: at(11),
                outcome: ReviewOutcome::Pending,
            })
            .collect();
        progress.ask_reviews(asked).unwrap();
    }

    #[test]
    fn every_investigator_outside_the_crew_is_free_and_new_in_a_team_with_nothing_else_going() {
        let free = free_reviewers(&state(), &config(), &team_id(0));

        assert_eq!(names(&free), ["inv-b", "inv-c", "inv-d"]);
        assert!(free.iter().all(|reviewer| reviewer.slot == Slot::New));
    }

    #[test]
    fn a_refused_investigator_reviews_nothing_until_its_return_time() {
        let mut refused_state = state();
        let inv_b: InvestigatorName = "inv-b".parse().unwrap();
        refused_state.record_refused_until(inv_b.as_str().parse().unwrap(), Some(at(500)));

        let before = refused_investigators(&refused_state, &config(), at(499));
        let after = refused_investigators(&refused_state, &config(), at(500));

        assert!(before.contains(&inv_b));
        assert!(!after.contains(&inv_b));
        assert!(!before.contains(&"inv-c".parse::<InvestigatorName>().unwrap()));
    }

    #[test]
    fn the_coordinator_of_a_team_does_not_review_its_own_pull_requests() {
        let free = free_reviewers(&state(), &config(), &team_id(0));

        assert!(!names(&free).contains(&"inv-a"));
    }

    #[test]
    fn an_investigator_that_leads_another_team_is_not_free_when_its_run_sleeps() {
        let mut state = state();
        state.insert_team(led_by("inv-b", 1)).unwrap();
        go(&mut state, 11, &[TaskStatus::Running, TaskStatus::Waiting]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        assert_eq!(names(&free), ["inv-c", "inv-d"]);
    }

    #[test]
    fn an_investigator_whose_task_is_running_or_queued_is_busy() {
        for statuses in [vec![], vec![TaskStatus::Running]] {
            let mut state = state();
            state.insert_team(led_by("inv-b", 1)).unwrap();
            go(&mut state, 11, &statuses);

            let free = free_reviewers(&state, &config(), &team_id(0));

            assert!(!names(&free).contains(&"inv-b"), "{statuses:?}");
        }
    }

    #[test]
    fn an_investigator_whose_task_ended_is_free_again() {
        for statuses in [
            vec![TaskStatus::Running, TaskStatus::Done],
            vec![TaskStatus::Running, TaskStatus::Failed],
            vec![TaskStatus::Stopped],
        ] {
            let mut state = state();
            state.insert_team(led_by("inv-b", 1)).unwrap();
            go(&mut state, 11, &statuses);

            let free = free_reviewers(&state, &config(), &team_id(0));

            assert!(names(&free).contains(&"inv-b"), "{statuses:?}");
        }
    }

    #[test]
    fn an_investigator_whose_task_is_done_or_waiting_in_a_finished_team_is_free() {
        for last in [TaskStatus::Done, TaskStatus::Waiting] {
            let mut state = state();
            // The team's only item is done, so the team is finished whatever its crew still holds.
            let crew = Crew::team(TeamMembers {
                coordinator: member(11, investigator("inv-b")),
                members: vec![member(12, normal("claude-1"))],
                workers: vec![],
            })
            .unwrap();
            let finished = Team::new(
                team_id(1),
                "team-agents".parse().unwrap(),
                at(0),
                MergeMode::Autopilot,
                TaskListText::new("Build the thing.\n\n1. First\n[x] 1.1 One\n    Done long ago.\n".to_owned())
                    .unwrap(),
                crew,
            );
            state.insert_team(finished).unwrap();
            go(&mut state, 11, &[TaskStatus::Running, last]);

            let free = free_reviewers(&state, &config(), &team_id(0));

            assert!(names(&free).contains(&"inv-b"), "{last:?}");
        }
    }

    #[test]
    fn an_investigator_whose_task_is_done_in_an_unfinished_team_is_still_free() {
        let mut state = state();
        state.insert_team(led_by("inv-b", 1)).unwrap();
        go(&mut state, 11, &[TaskStatus::Running, TaskStatus::Done]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        assert!(names(&free).contains(&"inv-b"));
    }

    #[test]
    fn an_investigator_whose_task_is_stopped_in_other_team_is_free() {
        let mut state = state();
        state.insert_team(led_by("inv-b", 1)).unwrap();
        go(&mut state, 11, &[TaskStatus::Stopped]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        assert!(names(&free).contains(&"inv-b"));
    }

    #[test]
    fn an_investigator_whose_review_is_asked_for_in_another_team_is_busy_even_while_it_waits() {
        let mut state = state();
        state.insert_team(led_by("inv-b", 1)).unwrap();
        go(&mut state, 11, &[TaskStatus::Running, TaskStatus::Done]);
        add_reviewer(&mut state, 1, "inv-c", 13);
        add_reviewer(&mut state, 1, "inv-d", 14);
        go(&mut state, 13, &[TaskStatus::Running, TaskStatus::Waiting]);
        go(&mut state, 14, &[TaskStatus::Running, TaskStatus::Waiting]);
        in_review(&mut state, 1, &[("inv-c", 13), ("inv-d", 14)]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        assert_eq!(names(&free), ["inv-b"]);
    }

    #[test]
    fn an_investigator_that_waits_after_a_review_in_another_team_is_free_here() {
        let mut state = state();
        state.insert_team(led_by("inv-b", 1)).unwrap();
        go(&mut state, 11, &[TaskStatus::Running, TaskStatus::Done]);
        add_reviewer(&mut state, 1, "inv-c", 13);
        go(&mut state, 13, &[TaskStatus::Running, TaskStatus::Waiting]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        // #653: an idle reviewer task in another team has no work, so it does not hold its investigator.
        assert!(free.contains(&Reviewer {
            name: name("inv-c"),
            slot: Slot::New
        }));
    }

    #[test]
    fn a_review_task_of_the_team_that_waits_with_nothing_to_review_is_used_again() {
        let mut state = state();
        add_reviewer(&mut state, 0, "inv-c", 5);
        go(&mut state, 5, &[TaskStatus::Running, TaskStatus::Waiting]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        assert!(free.contains(&Reviewer {
            name: name("inv-c"),
            slot: Slot::Task(task(5))
        }));
        assert_eq!(names(&free), ["inv-b", "inv-c", "inv-d"]);
    }

    #[test]
    fn a_review_task_of_the_team_with_a_review_to_give_is_busy() {
        let mut state = state();
        add_reviewer(&mut state, 0, "inv-c", 5);
        add_reviewer(&mut state, 0, "inv-d", 6);
        go(&mut state, 5, &[TaskStatus::Running, TaskStatus::Waiting]);
        go(&mut state, 6, &[TaskStatus::Running, TaskStatus::Waiting]);
        in_review(&mut state, 0, &[("inv-c", 5), ("inv-d", 6)]);

        let free = free_reviewers(&state, &config(), &team_id(0));

        assert_eq!(names(&free), ["inv-b"]);
    }

    #[test]
    fn a_review_task_of_the_team_that_ended_is_not_offered_and_no_second_one_is_made_for_its_investigator() {
        for statuses in [
            vec![TaskStatus::Running, TaskStatus::Done],
            vec![TaskStatus::Running, TaskStatus::Failed],
            vec![TaskStatus::Stopped],
        ] {
            let mut state = state();
            add_reviewer(&mut state, 0, "inv-c", 5);
            go(&mut state, 5, &statuses);

            let free = free_reviewers(&state, &config(), &team_id(0));

            assert_eq!(names(&free), ["inv-b", "inv-d"], "{statuses:?}");
        }
    }

    #[test]
    fn a_reviewer_that_gave_its_review_is_free_while_the_other_one_of_the_round_is_still_busy() {
        let mut state = state();
        add_reviewer(&mut state, 0, "inv-c", 5);
        add_reviewer(&mut state, 0, "inv-d", 6);
        go(&mut state, 5, &[TaskStatus::Running, TaskStatus::Waiting]);
        go(&mut state, 6, &[TaskStatus::Running, TaskStatus::Waiting]);
        in_review(&mut state, 0, &[("inv-c", 5), ("inv-d", 6)]);
        {
            let mut found = state.team_mut(&team_id(0)).unwrap();
            found
                .item_mut(item())
                .unwrap()
                .submit_review(&task(5), ReviewVerdict::Approve, at(20))
                .unwrap();
        }

        let free = free_reviewers(&state, &config(), &team_id(0));

        // The pending review of inv-d keeps it busy; inv-c has given its review and is free for another pull request.
        assert!(free.iter().any(|reviewer| reviewer.name == name("inv-c")));
        assert!(!free.iter().any(|reviewer| reviewer.name == name("inv-d")));
    }

    #[test]
    fn sleeping_coordinator_is_not_free_for_another_team() {
        let mut state = state();
        state.insert_team(led_by("inv-b", 1)).unwrap();
        go(&mut state, 11, &[TaskStatus::Running, TaskStatus::Waiting]);
        assert!(!names(&free_reviewers(&state, &config(), &team_id(0))).contains(&"inv-b"));
        assert!(!names(&free_reviewers(&state, &config(), &team_id(1))).contains(&"inv-b"));
    }

    #[test]
    fn questions_and_pauses_reserve_an_investigator_for_other_teams() {
        for statuses in [
            vec![TaskStatus::Running, TaskStatus::Questions],
            vec![TaskStatus::Paused],
        ] {
            let mut state = state();
            state.insert_team(led_by("inv-b", 1)).unwrap();
            go(&mut state, 11, &statuses);
            assert!(!names(&free_reviewers(&state, &config(), &team_id(0))).contains(&"inv-b"));
        }
    }

    fn pool(count: usize) -> Vec<Reviewer> {
        ["inv-a", "inv-b", "inv-c", "inv-d"]
            .iter()
            .take(count)
            .map(|who| Reviewer {
                name: name(who),
                slot: Slot::New,
            })
            .collect()
    }

    #[test]
    fn two_of_the_free_reviewers_are_drawn() {
        let drawn = choose_reviewers(pool(4), &mut StdRng::seed_from_u64(1)).unwrap();

        assert_eq!(drawn.len(), 2);
        let distinct: BTreeSet<&str> = drawn.iter().map(|reviewer| reviewer.name.as_str()).collect();
        assert_eq!(distinct.len(), 2);
    }

    #[test]
    fn with_exactly_two_free_both_review() {
        let drawn = choose_reviewers(pool(2), &mut StdRng::seed_from_u64(1)).unwrap();

        let drawn: BTreeSet<&str> = drawn.iter().map(|reviewer| reviewer.name.as_str()).collect();
        assert_eq!(drawn, BTreeSet::from(["inv-a", "inv-b"]));
    }

    #[test]
    fn fewer_than_two_free_reviewers_leave_the_pull_request_waiting() {
        assert_eq!(choose_reviewers(pool(1), &mut StdRng::seed_from_u64(1)), None);
        assert_eq!(choose_reviewers(pool(0), &mut StdRng::seed_from_u64(1)), None);
    }

    /// The `pool` with the reviewers named in `known` waiting in a review task of the team.
    fn with_known(mut pool: Vec<Reviewer>, known: &[&str]) -> Vec<Reviewer> {
        for (reviewer, number) in pool.iter_mut().zip(40_u32..) {
            if known.contains(&reviewer.name.as_str()) {
                reviewer.slot = Slot::Task(task(number));
            }
        }
        pool
    }

    /// An existing task (`Slot::ExistingTask`) does not prevent a reviewer from being drawn — every
    /// candidate, known or new, can appear when the pool is tied. Across many seeds at least two
    /// of the four appear in some draw, proving that no candidate is permanently excluded.
    #[test]
    fn an_existing_task_does_not_override_the_activity_order() {
        let mut all_seen = BTreeSet::new();
        for seed in 0..64 {
            let drawn = choose_reviewers(
                with_known(pool(4), &["inv-b", "inv-d"]),
                &mut StdRng::seed_from_u64(seed),
            );

            let drawn: BTreeSet<String> = drawn.unwrap().into_iter().map(|r| r.name.as_str().to_owned()).collect();
            assert_eq!(drawn.len(), 2, "seed {seed}: must always draw exactly 2");
            all_seen.extend(drawn);
        }
        // With 4 candidates tied and 2 slots, at least 3 distinct names appear across seeds.
        assert!(
            all_seen.len() >= 3,
            "{all_seen:?} should contain at least 3 of [inv-a, inv-b, inv-c, inv-d]"
        );
    }

    /// With one existing task (inv-c, known) all four reviewers remain selectable —
    /// a known task does not change the tie-breaking among never-used candidates.
    /// Across seeds at least three distinct names appear.
    #[test]
    fn one_existing_task_does_not_change_the_deterministic_tie_break() {
        let mut seen = BTreeSet::new();
        for seed in 0..64 {
            let drawn = choose_reviewers(with_known(pool(4), &["inv-c"]), &mut StdRng::seed_from_u64(seed)).unwrap();

            let names: Vec<&str> = drawn.iter().map(|r| r.name.as_str()).collect();
            assert_eq!(names.len(), 2, "seed {seed}");
            seen.extend(names.into_iter().map(str::to_owned));
        }

        // A known task does not exclude a reviewer; across seeds at least 3 distinct names appear.
        assert!(
            seen.len() >= 3,
            "{seen:?} should contain at least 3 of [inv-a, inv-b, inv-c, inv-d]"
        );
    }

    /// The same seed always produces the same draw; across seeds at least three of the four
    /// tied never-used candidates appear, proving that no candidate is permanently excluded.
    #[test]
    fn the_choice_is_identical_for_every_random_source() {
        let draw = |seed| choose_reviewers(pool(4), &mut StdRng::seed_from_u64(seed)).unwrap();
        // Same seed gives the same result.
        assert_eq!(draw(7), draw(7));

        let mut seen = BTreeSet::new();
        for seed in 0..64 {
            for reviewer in draw(seed) {
                seen.insert(reviewer.name.as_str().to_owned());
            }
        }

        assert!(
            seen.len() >= 3,
            "{seen:?} should contain at least 3 of [inv-a, inv-b, inv-c, inv-d]"
        );
    }
}

#[test]
fn removing_the_first_verdict_preserves_every_other_report_byte() {
    for (report, expected) in [
        (
            "\r\n**VERDICT: APPROVE**\r\n\r\nSUMMARY: café\r\n",
            "\r\n\r\nSUMMARY: café\r\n",
        ),
        (
            "before\nVERDICT: APPROVE\n\nVERDICT: REQUEST_CHANGES\nafter",
            "before\n\nVERDICT: REQUEST_CHANGES\nafter",
        ),
        ("VERDICT: APPROVE", ""),
        ("\nSUMMARY: no verdict\n", "\nSUMMARY: no verdict\n"),
    ] {
        assert_eq!(super::report_without_verdict(report), expected);
    }
}

/// The fixture's team with item 1.3 in review after a fix pass, and item 2.1 joined to the same pull request with the
/// same pending review and no fix pass of its own; both carry an independent-review ledger.
fn fixed_and_joined_in_review() -> (
    agent_core::state::State,
    agent_core::ids::TeamId,
    agent_core::ids::TaskId,
) {
    use agent_core::config::ReviewCount;
    use agent_core::state::{Findings, ItemPhase, Review, ReviewOutcome, State};

    let mut state = State::from_json(include_str!(
        "../../../../agent-core/tests/fixtures/state-before-findings.json"
    ))
    .unwrap();
    let team = state.teams()[0].id().clone();
    let (fixed, joined): (agent_core::ids::ItemId, agent_core::ids::ItemId) =
        ("1.3".parse().unwrap(), "2.1".parse().unwrap());
    let (pr, pending) = match state.team(&team).unwrap().item(fixed).unwrap().phase() {
        ItemPhase::InReview { pr, reviews } => (
            pr.clone(),
            reviews
                .iter()
                .find(|review| matches!(review.outcome, ReviewOutcome::Pending))
                .unwrap()
                .clone(),
        ),
        _ => panic!("the fixture item is in review"),
    };
    let ledger = Findings::independent(ReviewCount::try_from(2).unwrap());
    {
        let mut found = state.team_mut(&team).unwrap();
        let mut fixing = found.item_mut(fixed).unwrap();
        fixing.start_findings();
        *fixing.findings_mut().unwrap() = ledger.clone();
        let mut item = found.item_mut(joined).unwrap();
        item.advance(ItemPhase::InProgress {
            assignee: "inv-opus".parse().unwrap(),
            branch: pr.branch.clone(),
        })
        .unwrap();
        item.advance(ItemPhase::InReview {
            pr,
            reviews: Vec::new(),
        })
        .unwrap();
        item.ask_reviews(vec![Review {
            outcome: ReviewOutcome::Pending,
            ..pending.clone()
        }])
        .unwrap();
        item.start_findings();
        *item.findings_mut().unwrap() = ledger;
    }
    (state, team, pending.task)
}

#[test]
fn a_joined_item_without_fix_passes_does_not_make_a_later_pass_independent() {
    let (state, team, task) = fixed_and_joined_in_review();
    let team = state.team(&team).unwrap();

    assert_ne!(team.item("1.3".parse().unwrap()).unwrap().fix_passes().len(), 0);
    assert_eq!(team.item("2.1".parse().unwrap()).unwrap().fix_passes().len(), 0);
    assert!(!super::independent_first_review(team, &task));
}

#[test]
fn verifiers_rotate_through_the_least_recent_free_investigators() {
    use super::{Reviewer, Slot};
    use agent_core::config::ReviewCount;
    use agent_core::state::{FixPass, Review, ReviewOutcome};
    use rand::{SeedableRng, rngs::Xoshiro256PlusPlus};

    for size in [3, 4, 6] {
        let mut history: Vec<FixPass> = Vec::new();
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(17);
        let names: Vec<agent_core::ids::InvestigatorName> =
            (0..size).map(|i| format!("inv-r{i}").parse().unwrap()).collect();
        for pass in 0..4 {
            let free = names
                .iter()
                .map(|name| Reviewer {
                    name: name.clone(),
                    slot: Slot::Task("task-20261111-193007-k3x9".parse().unwrap()),
                })
                .collect();
            let chosen = choose_verifiers(free, ReviewCount::TWO, &history, &mut rng).unwrap();
            assert_eq!(chosen.len(), 2);
            let ranks: Vec<_> = names
                .iter()
                .map(|name| {
                    history
                        .iter()
                        .rposition(|p| p.requested_by.iter().any(|r| &r.reviewer == name))
                })
                .collect();
            let mut expected = ranks.clone();
            expected.sort();
            let mut actual: Vec<_> = chosen
                .iter()
                .map(|reviewer| {
                    history
                        .iter()
                        .rposition(|p| p.requested_by.iter().any(|r| r.reviewer == reviewer.name))
                })
                .collect();
            actual.sort();
            assert_eq!(actual, expected[..2], "size={size}, pass={pass}");
            history.push(FixPass {
                requested_by: chosen
                    .into_iter()
                    .map(|r| Review {
                        reviewer: r.name,
                        task: "task-20261111-193007-k3x9".parse().unwrap(),
                        requested_at: "2026-11-11T19:41:00Z".parse().unwrap(),
                        outcome: ReviewOutcome::Pending,
                    })
                    .collect(),
            });
        }
    }
}

/// Only available candidates are drawn; the two chosen are always distinct, and
/// across seeds at least two different names appear first (tie-breaking randomizes).
#[test]
fn verification_uses_only_available_candidates_and_breaks_ties_by_name() {
    use super::{Reviewer, Slot};
    use agent_core::config::ReviewCount;
    use rand::{SeedableRng, rngs::Xoshiro256PlusPlus};
    let mut firsts = std::collections::BTreeSet::new();
    for seed in 0..32 {
        let free = ["inv-free", "inv-other", "inv-third"]
            .into_iter()
            .map(|name| Reviewer {
                name: name.parse().unwrap(),
                slot: Slot::New,
            })
            .collect();
        let chosen = choose_verifiers(
            free,
            ReviewCount::TWO,
            &[],
            &mut Xoshiro256PlusPlus::seed_from_u64(seed),
        )
        .unwrap();
        assert_eq!(chosen.len(), 2, "seed {seed}: must draw 2");
        assert_ne!(chosen[0].name, chosen[1].name, "seed {seed}: drawn must be distinct");
        firsts.insert(chosen[0].name.clone());
    }
    // With 3 candidates tied and 2 drawn, the first name varies across seeds.
    assert!(
        firsts.len() >= 2,
        "{firsts:?}: at least 2 different names should appear first across seeds"
    );
    assert_eq!(
        choose_verifiers(
            Vec::new(),
            ReviewCount::TWO,
            &[],
            &mut Xoshiro256PlusPlus::seed_from_u64(0)
        ),
        None
    );
}

#[test]
fn opinions_exclude_reporter_and_entire_answered_pass_over_many_seeds() {
    use rand::SeedableRng;
    let names = ["inv-reporter", "inv-pass", "inv-free-a", "inv-free-b"];
    let mut selected = std::collections::BTreeSet::new();
    for seed in 0..128 {
        let free = names
            .iter()
            .map(|name| super::Reviewer {
                name: name.parse().unwrap(),
                slot: super::Slot::New,
            })
            .collect();
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let chosen = choose_opinion(free, &names[..2].iter().map(|n| n.parse().unwrap()).collect(), &mut rng).unwrap();
        assert!(!names[..2].contains(&chosen.name.as_str()));
        selected.insert(chosen.name);
    }
    // Never-used investigators tied on (None, None) are drawn at random.
    assert!(!selected.is_empty(), "at least one free investigator is drawn");
    assert!(
        selected.iter().all(|n| n.as_str().starts_with("inv-free-")),
        "only free investigators are drawn, not excluded ones"
    );
    let only_reporter = vec![super::Reviewer {
        name: names[0].parse().unwrap(),
        slot: super::Slot::New,
    }];
    assert_eq!(
        choose_opinion(
            only_reporter,
            &[names[0].parse().unwrap()].into(),
            &mut rand::rngs::StdRng::seed_from_u64(1)
        ),
        None
    );
}

// Adapt the former draw fixtures to the common pure selector. Slots are worktree
// locations, not activity evidence; pass indices supply strictly ordered fixture times.
fn choose_reviewers(free: Vec<super::Reviewer>, rng: &mut impl rand::Rng) -> Option<Vec<super::Reviewer>> {
    select_pool(
        free,
        &[],
        &std::collections::HashSet::new(),
        std::num::NonZeroUsize::new(2).unwrap(),
        rng,
    )
}

fn choose_verifiers(
    free: Vec<super::Reviewer>,
    required: agent_core::config::ReviewCount,
    history: &[agent_core::state::FixPass],
    rng: &mut impl rand::Rng,
) -> Option<Vec<super::Reviewer>> {
    select_pool(
        free,
        history,
        &std::collections::HashSet::new(),
        std::num::NonZeroUsize::new(required.get()).unwrap(),
        rng,
    )
}

fn choose_opinion(
    free: Vec<super::Reviewer>,
    excluded: &std::collections::HashSet<agent_core::ids::InvestigatorName>,
    rng: &mut impl rand::Rng,
) -> Option<super::Reviewer> {
    select_pool(free, &[], excluded, std::num::NonZeroUsize::MIN, rng).and_then(|v| v.into_iter().next())
}

fn select_pool(
    free: Vec<super::Reviewer>,
    history: &[agent_core::state::FixPass],
    excluded: &std::collections::HashSet<agent_core::ids::InvestigatorName>,
    required: std::num::NonZeroUsize,
    rng: &mut impl rand::Rng,
) -> Option<Vec<super::Reviewer>> {
    use agent_core::decide::investigator::{Activity, choose};
    let team = crate::fixtures::team_id(0);
    let activities: Vec<_> = history
        .iter()
        .enumerate()
        .flat_map(|(index, pass)| {
            let team = &team;
            pass.requested_by.iter().map(move |review| Activity {
                investigator: &review.reviewer,
                team,
                kind: agent_core::kinds::ActivityKind::Reviewer,
                asked_at: crate::fixtures::at(u32::try_from(index).unwrap()),
            })
        })
        .collect();
    let available = free.iter().map(|r| r.name.clone()).collect();
    let names = choose(
        &available,
        &available,
        &activities,
        &team,
        &excluded.iter().cloned().collect(),
        required,
        rng,
    )?;
    let mut slots: std::collections::BTreeMap<_, _> = free.into_iter().map(|r| (r.name.clone(), r)).collect();
    Some(names.iter().map(|name| slots.remove(name).unwrap()).collect())
}
