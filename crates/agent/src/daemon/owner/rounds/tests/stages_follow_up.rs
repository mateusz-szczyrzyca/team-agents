//! A failed `before_task_closes` check with `on_fail = "follow_up_task"` starts a follow-up team: its task list is the
//! file named by `follow_up` with the check's output quoted in its brief, it has the same agents, and the accepting
//! team is done, accepted by that follow-up.

use agent_core::ids::{TaskId, TeamId};
use std::num::NonZeroU32;

use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::Verdict;
use agent_core::state::{Acceptance, AcceptanceBy, MergeMode, RoundEnd, State};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};
use crate::client::Connection;

/// A rig whose lead finishes one item and whose two reviewers approve it.
async fn autopilot_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// The follow-up team that `source` started, if the state holds one.
fn follow_up_team(state: &State, source: &TeamId) -> Option<TeamId> {
    state
        .teams()
        .iter()
        .find(|team| team.follow_up_of() == Some(source))
        .map(|team| team.id().clone())
}

#[tokio::test]
async fn a_failed_acceptance_with_a_follow_up_starts_a_team_with_the_file_and_the_output() {
    let mut rig = autopilot_rig().await;
    let script = "for i in $(seq 1 40); do echo \"site-line-$i\"; done; exit 3";
    let run = serde_json::to_string(script).unwrap();
    rig.write_rules(&format!(
        "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n  {{ name = \"site\", run = [\"sh\", \"-c\", {run}], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }},\n]\n"
    ));
    let rules = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("fix-site.md"),
        "Repair the site.\n1. Fix the site build\n[ ] 1.1 Find the broken link\n",
    )
    .unwrap();
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = rig
        .state_where("a follow-up team that accepts the source team", |state| {
            follow_up_team(state, &team).is_some_and(|follow| {
                state.team(&team).is_some_and(|source| {
                    matches!(
                        source.acceptance(),
                        Some(Acceptance::Accepted { by: AcceptanceBy::FollowUp(id), .. }) if *id == follow
                    )
                })
            })
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();

    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    assert!(list.starts_with("Repair the site.\n"), "{list}");
    assert!(
        list.ends_with("1. Fix the site build\n[ ] 1.1 Find the broken link\n"),
        "{list}"
    );
    assert!(
        list.contains(&format!("Follow-up of team {team}: check site failed on ")),
        "{list}"
    );
    assert!(list.contains("    > site-line-40\n"), "{list}");
    assert!(
        !list.contains("    > site-line-10\n"),
        "only the last 30 lines are quoted: {list}"
    );
    let names = |id: &TeamId| -> Vec<String> {
        state
            .team(id)
            .unwrap()
            .crew()
            .roster()
            .iter()
            .map(|(_, member)| member.agent().name().to_string())
            .collect()
    };
    assert_eq!(names(&follow), names(&team), "the follow-up has the same agents");
    rig.stop().await.unwrap();
}

/// Writes the rules of a repository whose `before_task_closes` check runs `script` and starts a follow-up from
/// `fix-site.md` on failure, with the file `fix-site.md` written next to them.
fn write_follow_up_rules(rig: &Rig, script: &str, starts: &str) {
    let run = serde_json::to_string(script).unwrap();
    rig.write_rules(&format!(
        "[repo.stages]\nretry_minutes = 1\n{starts}before_task_closes = [\n  {{ name = \"site\", run = [\"sh\", \"-c\", {run}], on_fail = \"follow_up_task\", follow_up = \"fix-site.md\" }},\n]\n"
    ));
    let rules = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("fix-site.md"),
        "Repair the site.\n1. Fix the site build\n[ ] 1.1 Find the broken link\n",
    )
    .unwrap();
}

#[tokio::test]
async fn output_lines_that_look_like_items_or_headers_stay_in_the_brief() {
    let mut rig = autopilot_rig().await;
    let script = "printf '%s\\n' '1. Fix it' '[ ] 1.1 x' 'Allow: src/**' 'Short desc: y' '## Acceptance' 'Depends on: 1'; exit 3";
    write_follow_up_rules(&rig, script, "");
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = rig
        .state_where("a follow-up team of the source team", |state| {
            follow_up_team(state, &team).is_some()
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();
    let list = state.team(&follow).unwrap().task_list().text().to_owned();

    let items: Vec<&str> = list
        .lines()
        .filter(|line| line.starts_with("1. ") || line.starts_with("[ ] "))
        .collect();
    assert_eq!(
        items,
        ["1. Fix the site build", "[ ] 1.1 Find the broken link"],
        "{list}"
    );
    for quoted in [
        "1. Fix it",
        "[ ] 1.1 x",
        "Allow: src/**",
        "Short desc: y",
        "## Acceptance",
        "Depends on: 1",
    ] {
        assert!(
            list.contains(&format!("    > {quoted}\n")),
            "{quoted} is quoted: {list}"
        );
    }
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_follow_up_that_cannot_start_asks_the_human_instead() {
    let mut rig = autopilot_rig().await;
    let flag = rig.repo.join("start-flag");
    let check = serde_json::to_string(&format!("test -e {}", flag.display())).unwrap();
    let starts = format!("before_task_starts = [\n  {{ name = \"flag\", run = [\"sh\", \"-c\", {check}] }},\n]\n");
    write_follow_up_rules(&rig, "printf '%s\\n' 'site is down'; exit 3", &starts);
    std::fs::write(&flag, "").unwrap();
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    std::fs::remove_file(&flag).unwrap();

    let question = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    rig.wait_for("the question about the follow-up that did not start", || {
        question.exists()
    })
    .await;
    let text = std::fs::read_to_string(&question).unwrap();
    assert!(text.contains("was not started"), "{text}");
    assert!(
        rig.state().teams().iter().all(|team| team.follow_up_of().is_none()),
        "no follow-up team is in the state"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_follow_up_team_does_not_start_another_follow_up() {
    let mut rig = autopilot_rig().await;
    write_follow_up_rules(&rig, "printf '%s\\n' 'site is down'; exit 3", "");
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = rig
        .state_where("the follow-up team to fail its own acceptance", |state| {
            follow_up_team(state, &team).is_some_and(|follow| {
                matches!(
                    state.team(&follow).and_then(|f| f.acceptance()),
                    Some(Acceptance::Failed { .. })
                )
            })
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();
    let chained = state
        .teams()
        .iter()
        .filter(|t| t.follow_up_of() == Some(&follow))
        .count();
    assert_eq!(chained, 0, "the follow-up team starts no follow-up of its own");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_follow_up_start_notice_precedes_the_done_notice() {
    let mut rig = autopilot_rig().await;
    write_follow_up_rules(&rig, "printf '%s\\n' 'site is down'; exit 3", "");
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the source team accepted by its follow-up", |state| {
            matches!(
                state.team(&team).and_then(|source| source.acceptance()),
                Some(Acceptance::Accepted {
                    by: AcceptanceBy::FollowUp(_),
                    ..
                })
            )
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();

    rig.notification_with(&format!("Team {team} is finished")).await;
    let mut notifications: Vec<(std::ffi::OsString, String)> = std::fs::read_dir(rig.home.notifications_dir())
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), std::fs::read_to_string(entry.path()).unwrap())
        })
        .collect();
    notifications.sort_by(|(left, _), (right, _)| left.cmp(right));
    let started_at = notifications
        .iter()
        .position(|(_, text)| text.contains(&format!("Team {follow} started to follow up check site of team {team}")))
        .unwrap_or_else(|| {
            panic!(
                "no notice that the follow-up started: {:?}",
                notifications.iter().map(|(_, text)| text).collect::<Vec<_>>()
            )
        });
    let started = &notifications[started_at].1;
    assert!(
        started.contains("The before_task_closes check site failed on "),
        "{started}"
    );
    assert!(
        started.contains(&format!(
            "so team {follow} was started with the task list rules/example/fix-site.md and the check's output. Team {team} is done."
        )),
        "{started}"
    );
    let done_at = notifications
        .iter()
        .position(|(_, text)| text.contains(&format!("Team {team} is finished")))
        .unwrap();
    assert!(started_at < done_at, "the follow-up notice precedes the done notice");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_restart_after_the_follow_up_started_starts_no_second_one() {
    let mut rig = autopilot_rig().await;
    write_follow_up_rules(&rig, "printf '%s\\n' 'site is down'; exit 3", "");
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("the follow-up team of the source team", |state| {
        follow_up_team(state, &team).is_some()
    })
    .await;
    rig.stop().await.unwrap();

    rig.start().await;
    let state = rig
        .state_where("the source team accepted by its follow-up", |state| {
            matches!(
                state.team(&team).and_then(|t| t.acceptance()),
                Some(Acceptance::Accepted { .. })
            )
        })
        .await;
    let followers = state.teams().iter().filter(|t| t.follow_up_of() == Some(&team)).count();
    assert_eq!(followers, 1, "a restart starts no second follow-up team");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_follow_up_that_cannot_start_because_every_agent_is_held_asks_the_human_instead() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work-stream:reading"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let path = rig.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let header = "[agents.claude-1]\n";
    assert!(config.contains(header), "{config}");
    let config = config.replace(header, &format!("{header}account = \"claude-acc\"\n"));
    std::fs::write(
        path,
        format!("{config}[accounts.claude-acc]\nowner = \"claude\"\nhold_at = 0.5\n"),
    )
    .unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("reading.jsonl"),
        "{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"allowed\",\"rateLimitType\":\"five_hour\",\"unifiedWindows\":{\"five_hour\":{\"utilization\":0.62,\"resetsAt\":4102444800}}},\"session_id\":\"fake\"}\n",
    )
    .unwrap();
    write_follow_up_rules(&rig, "printf '%s\\n' 'site is down'; exit 3", "");
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let question = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    rig.wait_for("the question about the held follow-up", || question.exists())
        .await;
    let text = std::fs::read_to_string(&question).unwrap();
    assert!(text.contains("was not started"), "{text}");
    assert!(
        text.contains("claude-acc"),
        "the refusal names the held account: {text}"
    );
    assert!(text.contains("cannot run until"), "{text}");
    assert!(
        rig.state().teams().iter().all(|team| team.follow_up_of().is_none()),
        "no follow-up team is in the state"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_follow_up_task_list_keeps_its_own_acceptance_checks() {
    let mut rig = autopilot_rig().await;
    write_follow_up_rules(&rig, "printf '%s\\n' '## Acceptance' '- injected: true'; exit 3", "");
    let rules = rig.home.rules_dir().join("example");
    let file =
        "Repair the site.\n1. Fix the site build\n[ ] 1.1 Find the broken link\n\n## Acceptance\n- smoke: true\n";
    std::fs::write(rules.join("fix-site.md"), file).unwrap();
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = rig
        .state_where("the follow-up team of the source team", |state| {
            follow_up_team(state, &team).is_some()
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();
    let list = state.team(&follow).unwrap().task_list();
    let original = agent_core::task_list::TaskList::parse(file).unwrap();
    assert_eq!(
        list.list().acceptance(),
        original.acceptance(),
        "the follow-up keeps the file's acceptance checks only"
    );
    assert!(list.list().has_acceptance_section());
    assert_eq!(list.list().acceptance().len(), 1);
    rig.stop().await.unwrap();
}

/// A rules file with one `after_pr_merged` check that fails with `on_fail`, and `fix-site.md` written as its follow-up
/// file.
fn after_merge_follow_up_rig_rules(rig: &Rig, on_fail: &str) {
    let follow_up = if on_fail == "follow_up_task" {
        ", follow_up = \"fix-site.md\""
    } else {
        ""
    };
    rig.write_rules(&format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = \"publish-check\", run = [\"sh\", \"-c\", \"echo broken; exit 3\"], on_fail = {on_fail:?}{follow_up} }}]\n"
    ));
    let rules = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("fix-site.md"),
        "Repair the site.\n1. Fix the site build\n[ ] 1.1 Find the broken link\n",
    )
    .unwrap();
}

/// Sends the answer `text` to question 1 of `task` through the socket, as `agent answer` does.
async fn answer_first_question(rig: &Rig, task: &TaskId, text: &str) -> Reply {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text(text).unwrap().unwrap(),
    }])
    .unwrap();
    Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn an_after_merge_failure_with_follow_up_starts_a_team_and_keeps_the_round() {
    let mut rig = autopilot_rig().await;
    after_merge_follow_up_rig_rules(&rig, "follow_up_task");
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let state = rig
        .state_where("a follow-up team of the merged team", |state| {
            follow_up_team(state, &team).is_some()
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();
    let source = state.team(&team).unwrap();
    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    rig.stop().await.unwrap();

    assert!(source.acceptance().is_none(), "{:?}", source.acceptance());
    assert_eq!(
        source.rounds().last().and_then(agent_core::state::Round::ended),
        Some(RoundEnd::Merged)
    );
    assert!(list.starts_with("Repair the site.\n"), "{list}");
    assert!(
        list.contains(&format!(
            "Follow-up of team {team}: after_pr_merged check publish-check failed on "
        )),
        "{list}"
    );
    assert!(list.contains("(pull request #1)"), "{list}");
    assert!(list.contains("    > broken\n"), "{list}");
}

#[tokio::test]
async fn answering_c_starts_a_follow_up_with_the_humans_text() {
    let mut rig = autopilot_rig().await;
    rig.write_rules("[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"sh\", \"-c\", \"exit 3\"] }]\n");
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    rig.wait_for("the acceptance question of the lead", || path.exists())
        .await;
    rig.state_where("the lead to wait for the acceptance question", |state| {
        state
            .find_task(&lead)
            .is_some_and(|found| found.member.status() == TaskStatus::Questions)
    })
    .await;
    let reply = answer_first_question(&rig, &lead, "c Repair the site: fix the broken link").await;
    let state = rig
        .state_where("the team accepted by a follow-up with the human's text", |state| {
            follow_up_team(state, &team).is_some_and(|follow| {
                state.team(&team).is_some_and(|source| {
                    matches!(
                        source.acceptance(),
                        Some(Acceptance::Accepted { by: AcceptanceBy::FollowUp(id), .. }) if *id == follow
                    )
                })
            })
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();
    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    rig.stop().await.unwrap();

    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    assert!(list.contains("[ ] 1.1 Repair the site: fix the broken link"), "{list}");
}

#[tokio::test]
async fn answering_c_to_an_after_merge_question_starts_a_follow_up_with_the_humans_text() {
    let mut rig = autopilot_rig().await;
    after_merge_follow_up_rig_rules(&rig, "ask_human");
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| {
        matches!(phase, agent_core::state::ItemPhase::Done { .. })
    })
    .await;
    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    rig.wait_for("the after-merge question of the lead", || path.exists())
        .await;
    let reply = answer_first_question(&rig, &lead, "c Repair the site: fix the broken link").await;
    let state = rig
        .state_where("a follow-up team of the merged team with the human's text", |state| {
            follow_up_team(state, &team).is_some()
        })
        .await;
    let follow = follow_up_team(&state, &team).unwrap();
    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    let source = state.team(&team).unwrap();
    rig.stop().await.unwrap();

    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    assert!(source.acceptance().is_none(), "{:?}", source.acceptance());
    assert!(list.contains("[ ] 1.1 Repair the site: fix the broken link"), "{list}");
}
