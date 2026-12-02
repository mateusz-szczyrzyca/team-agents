//! Contracts for current-team rows.

use super::*;
use agent_core::state::{Crew, ItemPhase, Member, MergeMode, Participant, PullRequest, TaskListText, Timestamp};
use agent_core::status::TaskStatus;

/// A solo team whose one item may have an open round.
fn team(n: u8, status: TaskStatus, pull: Option<u32>) -> Team {
    let at: Timestamp = format!("2026-11-30T12:00:{n:02}Z").parse().unwrap();
    let task = format!("task-20261130-1200{n:02}-aaaa").parse().unwrap();
    let mut member = Member::new(task, Participant::Normal("codex-1".parse().unwrap()));
    member.transition(TaskStatus::Running).unwrap();
    if status != TaskStatus::Running {
        member.transition(status).unwrap();
    }
    let list = if status == TaskStatus::Done {
        "Short desc: Done\n\nCompleted.\n\n1. Work\n[x] 1.1 Finish\n"
    } else {
        "Short desc: Build <日本語>\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n"
    };
    let mut team = Team::new(
        format!("team-20261130-1200{n:02}-aaaa").parse().unwrap(),
        "example".parse().unwrap(),
        at,
        MergeMode::NoMerge,
        TaskListText::new(list.into()).unwrap(),
        Crew::solo(member).unwrap(),
    );
    if status == TaskStatus::Running {
        team.open_round(
            format!("round-20261130-1200{n:02}-aaaa").parse().unwrap(),
            Some("1.1".parse().unwrap()),
            at,
        )
        .unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        item.advance(ItemPhase::InProgress {
            assignee: "codex-1".parse().unwrap(),
            branch: "feature".parse().unwrap(),
        })
        .unwrap();
        if let Some(number) = pull {
            item.advance(ItemPhase::InReview {
                pr: PullRequest {
                    number: agent_core::state::PrNumber::new(std::num::NonZeroU32::new(number).unwrap()),
                    branch: "feature".parse().unwrap(),
                    opened_at: at,
                },
                reviews: vec![],
            })
            .unwrap();
        }
    }
    team
}

/// The absence of auxiliary files must not hide an otherwise visible team.
fn row(team: &Team) -> TeamRow<'_> {
    TeamRow {
        team,
        step: None,
        repo: None,
        draft: DraftPull::Absent,
    }
}

#[test]
fn current_teams_excludes_closed_and_links_the_newest_running_team_first() {
    let local = team(1, TaskStatus::Running, None);
    let pull = team(2, TaskStatus::Running, Some(42));
    let closed = team(3, TaskStatus::Done, None);
    let mut remote = row(&pull);
    remote.repo = Some(RepoSlug::from_remote_url("git@github.com:example/project.git").unwrap());
    remote.draft = DraftPull::Open;
    remote.step = Some("1.2 Write <code>".into());
    let html = render(&[row(&local), row(&closed), remote]);
    assert_eq!(html.matches("data-team=\"").count(), 2);
    assert!(html.find(pull.id().as_str()).unwrap() < html.find(local.id().as_str()).unwrap());
    assert!(html.contains(&format!("href=\"/team/{}\"", pull.id())));
    assert!(html.contains("href=\"/task/task-20261130-120002-aaaa\""));
    assert!(html.contains("href=\"https://github.com/example/project/pull/42\""));
    assert!(html.contains("PR #42</a> (draft)"));
    assert!(html.contains("local only"));
    assert!(html.contains("item 1.1"));
    assert!(html.contains("1.2 Write &lt;code&gt;"));
    assert!(html.contains("Build &lt;日本語&gt;"));
    assert!(!html.contains("Build <日本語>"));
}

#[test]
fn current_teams_sorts_running_asking_waiting_then_paused() {
    let paused = team(4, TaskStatus::Paused, None);
    let waiting = team(3, TaskStatus::Waiting, None);
    let asking = team(2, TaskStatus::Questions, None);
    let running = team(1, TaskStatus::Running, None);
    let html = render(&[row(&paused), row(&waiting), row(&asking), row(&running)]);
    assert!(
        [&running, &asking, &waiting, &paused]
            .into_iter()
            .all(|t| html.contains(t.id().as_str()))
    );
    let positions: Vec<_> = [&running, &asking, &waiting, &paused]
        .into_iter()
        .map(|t| html.find(t.id().as_str()).unwrap())
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    for text in ["waiting", "asking", "paused"] {
        assert!(html.contains(text));
    }
}

#[test]
fn current_teams_keeps_a_plain_pr_label_without_an_origin() {
    let team = team(1, TaskStatus::Running, Some(7));
    let html = render(&[row(&team)]);
    assert!(html.contains("PR #7"));
    assert!(!html.contains("github.com"));
    assert!(!html.contains("(draft)"));
}

#[test]
fn current_teams_empty_block_has_the_fragment_contract() {
    let html = render(&[]);
    for attr in [
        "id=\"current-teams\"",
        "hx-get=\"/fragment/current-teams\"",
        "hx-trigger=\"sse:state\"",
        "hx-swap=\"outerHTML\"",
    ] {
        assert!(html.contains(attr));
    }
}

#[test]
fn current_teams_itemless_team_needs_a_reported_done_run_to_close() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;
    for reported in [None, Some(RunOutcome::Failed), Some(RunOutcome::Done)] {
        let base = team(1, TaskStatus::Running, None);
        let (_, member) = base.crew().roster().into_iter().next().unwrap();
        let mut member = member.clone();
        if let Some(outcome) = reported {
            member
                .begin_run("run-20261130-120001-aaaa".parse().unwrap(), base.created_at(), None)
                .unwrap();
            member.end_run(base.created_at(), RunEnd::Reported { outcome }).unwrap();
        }
        member.transition(TaskStatus::Done).unwrap();
        let team = Team::new(
            base.id().clone(),
            base.repo().clone(),
            base.created_at(),
            base.merge(),
            TaskListText::new("A brief without items.".into()).unwrap(),
            Crew::solo(member).unwrap(),
        );
        let html = render(&[row(&team)]);
        assert_eq!(
            html.matches("data-team=\"").count(),
            usize::from(reported != Some(RunOutcome::Done))
        );
    }
}

#[test]
fn current_teams_uses_the_newest_open_round() {
    let base = team(1, TaskStatus::Running, None);
    let mut team = Team::new(
        base.id().clone(),
        base.repo().clone(),
        base.created_at(),
        base.merge(),
        TaskListText::new("Work.\n\n1. Stage\n[ ] 1.1 Old\n[ ] 1.2 New\n".into()).unwrap(),
        base.crew().clone(),
    );
    for (id, second) in [("1.1", "01"), ("1.2", "02")] {
        let at = format!("2026-11-30T12:00:{second}Z").parse().unwrap();
        team.open_round(
            format!("round-20261130-1200{second}-aaaa").parse().unwrap(),
            Some(id.parse().unwrap()),
            at,
        )
        .unwrap();
        team.item_mut(id.parse().unwrap())
            .unwrap()
            .advance(ItemPhase::InProgress {
                assignee: "codex-1".parse().unwrap(),
                branch: format!("feature-{second}").parse().unwrap(),
            })
            .unwrap();
    }
    let html = render(&[row(&team)]);
    assert!(html.contains("item 1.2"));
    assert!(!html.contains("item 1.1"));
}

#[test]
fn current_teams_description_links_to_the_coordinator_not_the_holder() {
    use agent_core::state::TeamMembers;
    let base = team(1, TaskStatus::Running, None);
    let holder = base.crew().roster().into_iter().next().unwrap().1.clone();
    let lead = Member::new(
        "task-20261130-120009-aaaa".parse().unwrap(),
        Participant::Normal("claude-1".parse().unwrap()),
    );
    let mut team = Team::new(
        base.id().clone(),
        base.repo().clone(),
        base.created_at(),
        base.merge(),
        base.task_list().clone(),
        Crew::team(TeamMembers {
            coordinator: lead,
            members: vec![holder],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(
        "round-20261130-120001-aaaa".parse().unwrap(),
        Some("1.1".parse().unwrap()),
        base.created_at(),
    )
    .unwrap();
    team.item_mut("1.1".parse().unwrap())
        .unwrap()
        .advance(ItemPhase::InProgress {
            assignee: "codex-1".parse().unwrap(),
            branch: "feature".parse().unwrap(),
        })
        .unwrap();
    let html = render(&[row(&team)]);
    assert!(html.contains("href=\"/task/task-20261130-120009-aaaa\""));
    assert!(!html.contains("href=\"/task/task-20261130-120001-aaaa\""));
}

#[test]
fn current_teams_waiting_members_remain_visible_when_items_are_done() {
    let base = team(1, TaskStatus::Waiting, None);
    let team = Team::new(
        base.id().clone(),
        base.repo().clone(),
        base.created_at(),
        base.merge(),
        TaskListText::new("Work.\n\n1. Stage\n[x] 1.1 Done\n".into()).unwrap(),
        base.crew().clone(),
    );
    let html = render(&[row(&team)]);
    assert_eq!(html.matches("data-team=\"").count(), 1);
    assert!(html.contains("waiting"));
}

#[test]
fn current_teams_without_an_open_round_wait_instead_of_showing_idle_crew_status() {
    let running = team(1, TaskStatus::Running, None);
    for status in [
        TaskStatus::Running,
        TaskStatus::Queued,
        TaskStatus::Stopped,
        TaskStatus::Failed,
        TaskStatus::Done,
    ] {
        let base = if status == TaskStatus::Queued {
            let member = Member::new(
                "task-20261130-120002-aaaa".parse().unwrap(),
                Participant::Normal("codex-1".parse().unwrap()),
            );
            Crew::solo(member).unwrap()
        } else {
            team(2, status, None).crew().clone()
        };
        let waiting = Team::new(
            "team-20261130-120002-aaaa".parse().unwrap(),
            running.repo().clone(),
            "2026-11-30T12:00:02Z".parse().unwrap(),
            running.merge(),
            running.task_list().clone(),
            base,
        );
        let html = render(&[row(&waiting), row(&running)]);
        assert!(
            html.contains(" <span class=\"state\" data-state-word=\"waiting\">waiting</span> at "),
            "{status:?}"
        );
        assert!(html.find(running.id().as_str()).unwrap() < html.find(waiting.id().as_str()).unwrap());
        assert_eq!(html.matches("item 1.1").count(), 1);
    }
}
