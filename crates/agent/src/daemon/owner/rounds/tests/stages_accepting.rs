//! `[repo.stages] before_task_closes` checks turn a finished team into an accepting team: the checks run on origin's
//! base tip for the team's lead task, a passing acceptance closes the team as before, a failing one keeps the team open
//! and tells the human once for each failed check and commit, and a daemon restart re-runs a cut checking job.

use std::fmt::Write as _;
use std::num::NonZeroU32;

use agent_core::config::{CheckName, StageName};
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::TaskId;
use agent_core::ids::TeamId;
use agent_core::log::LogEvent;
use agent_core::protocol::{
    AcceptRequest, AgentList, AnswerInput, AnswerList, AnswerRequest, Client, Command, FailureKind, Reply, RunRequest,
    StatusRequest,
};
use agent_core::questions::{QuestionsFile, Verdict};
use agent_core::state::{
    Acceptance, AcceptanceBy, AnsweredVia, ItemPhase, MergeMode, QuestionState, StageCheckOutcome, StageCheckRecord,
    State, TaskListText,
};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, git, investigator, normal};
use crate::client::{ClientError, Connection};

/// A rules file with `retry_minutes = 1` and the `before_task_closes` checks `checks`, each a `sh -c` script.
fn closing_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(text, "  {{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }},").unwrap();
    }
    text.push_str("]\n");
    text
}

/// The same rules as [`closing_rules`] with every closing check set to `on_fail = "notify"`.
fn notify_closing_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(
            text,
            "  {{ name = {name:?}, run = [\"sh\", \"-c\", {run}], on_fail = \"notify\" }},"
        )
        .unwrap();
    }
    text.push_str("]\n");
    text
}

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

/// Waits until `task` has at least `count` saved stage records and returns them.
async fn stage_records(rig: &Rig, task: &TaskId, count: usize) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("{count} stage record(s) of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.len() >= count)
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

/// The number of lines in the file at `path`, or zero when it does not exist.
fn lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

/// The names of `checks`, in order.
fn check_names(checks: &[CheckName]) -> Vec<&str> {
    checks.iter().map(CheckName::as_str).collect()
}

/// Sends `agent accept` for `team` to the running daemon.
async fn accept(rig: &Rig, team: &TeamId) -> Result<Reply, ClientError> {
    Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Accept(AcceptRequest { team: team.clone() }))
        .await
}

/// The kind and message of a refused reply.
fn accept_refusal(result: Result<Reply, ClientError>) -> (FailureKind, String) {
    match result {
        Err(ClientError::Refused(failure)) => (failure.kind, failure.message),
        other => panic!("a refusal was expected: {other:?}"),
    }
}

/// Waits for the acceptance question `number` of `lead` to be open in `rig`'s state and returns the state and the
/// question's text.
async fn wait_for_acceptance_question(rig: &Rig, lead: &TaskId, number: u32) -> (State, String) {
    let path = rig.home.questions_file(lead, NonZeroU32::new(number).unwrap());
    rig.wait_for(&format!("acceptance question {number} of {lead}"), || {
        if rig
            .notifications()
            .iter()
            .any(|note| note.contains("before team") && note.contains("is done failed"))
        {
            panic!("a failed ask_human acceptance sent the old notice instead of asking the lead");
        }
        path.exists()
    })
    .await;
    let state = rig
        .state_where(
            &format!("the lead {lead} to wait for acceptance question {number}"),
            |state| {
                state.find_task(lead).is_some_and(|found| {
                    found.member.status() == TaskStatus::Questions
                        && found.member.questions().len() == number as usize
                        && found
                            .member
                            .open_question()
                            .is_some_and(|question| question.number().get() == number)
                })
            },
        )
        .await;
    (state, std::fs::read_to_string(&path).unwrap())
}

/// Sends an answer with verdict `text` to question `number` of `task` through the socket, as `agent answer` does.
async fn submit_answer(rig: &Rig, task: &TaskId, number: u32, text: &str) -> Result<Reply, ClientError> {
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
                number: NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
}

/// Answers question `number` of `task` with `text` through the socket and asserts it was applied.
async fn answer(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let reply = submit_answer(rig, task, number, text).await.unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// The kind and message of a refused answer.
fn answer_refusal(result: Result<Reply, ClientError>) -> (FailureKind, String) {
    match result {
        Err(ClientError::Refused(failure)) => (failure.kind, failure.message),
        other => panic!("a refusal was expected: {other:?}"),
    }
}

/// Sends a status request to prove the restarted owner finished its recovery, and returns the recovered state.
async fn status_after_recovery(rig: &Rig) -> State {
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    rig.state()
}

/// Waits until the daemon log reports that the stage check of `task` was cancelled.
async fn wait_for_stage_cancelled(rig: &Rig, task: &TaskId) {
    rig.wait_for(&format!("the stage check of {task} to be cancelled"), || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.event() == LogEvent::RequestRefused
                        && row.task() == Some(task)
                        && row.message() == "a stage check was not run or not recorded"
                })
            })
    })
    .await;
}

/// Waits until the daemon log has a `team_changed` row of `team` with `change`.
async fn wait_for_team_changed(rig: &Rig, team: &TeamId, change: &str) {
    rig.wait_for(&format!("team_changed {change} of {team}"), || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.event() == LogEvent::TeamChanged
                        && row.team() == Some(team)
                        && row.fields().get("change").and_then(|value| value.as_str()) == Some(change)
                })
            })
    })
    .await;
}

/// Sends a `run` request for `list` to the running daemon and returns the kind and message of its refusal.
async fn run_refusal(rig: &Rig, list: &str) -> (FailureKind, String) {
    let request = RunRequest {
        allow_unpushed_base: false,
        repo: "example".parse().unwrap(),
        checkout: rig.repo.to_str().unwrap().parse().unwrap(),
        agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
        task_list: TaskListText::new(list.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    };
    let result = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Run(request))
        .await;
    match result {
        Err(ClientError::Refused(failure)) => (failure.kind, failure.message),
        other => panic!("a refusal was expected: {other:?}"),
    }
}

/// Moves `origin/main` forward by one commit that adds the file `file`.
fn move_base_with(rig: &Rig, file: &str) {
    git(&rig.repo, &["fetch", "-q", "origin", "main:refs/remotes/origin/main"]);
    git(&rig.repo, &["checkout", "-q", "-B", "main", "origin/main"]);
    std::fs::write(rig.repo.join(file), "on the base\n").unwrap();
    git(&rig.repo, &["add", file]);
    git(&rig.repo, &["commit", "-q", "-m", "Move the base"]);
    let origin = rig.origin.to_str().unwrap();
    git(&rig.repo, &["push", "-q", origin, "HEAD:refs/heads/main"]);
}

#[tokio::test]
async fn a_finished_team_with_checks_before_closing_is_accepting_and_runs_them_on_the_base_tip() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let head = rig.home.root().join("base-head");
    let started = rig.home.root().join("check-started");
    let script = format!("git rev-parse HEAD > {head:?}; touch {started:?}; sleep 30");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(acceptance, Some(Acceptance::Pending)),
        "a team with before_task_closes checks starts pending, was {acceptance:?}"
    );

    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.wait_for("the finished team to run its checks or close", || {
        started.exists() || rig.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "the team stays open while its acceptance checks run: {notifications:?}"
    );

    let base_tip = rig.remote_tip("main");
    rig.wait_for("the base head recorded by the check", || head.exists())
        .await;
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), base_tip);
    let state = rig
        .state_where("the accepting team to be checking", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Checking { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Checking { commit, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert!(rig.worktree(&lead).exists(), "the worktrees stay until the team closes");
    wait_for_team_changed(&rig, &team, "accepting").await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_passing_acceptance_closes_the_team_as_today() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("base-head");
    let script = format!("git rev-parse HEAD > {head:?}; exit 0");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.notification_with("is finished").await;
    let base_tip = rig.remote_tip("main");
    rig.wait_for("the merged worktree to be removed", || !rig.worktree(&lead).exists())
        .await;
    let state = rig.state();
    let team_state = state.team(&team).expect("team in state");
    let acceptance = team_state.acceptance().cloned();
    let Some(Acceptance::Accepted { by, .. }) = acceptance else {
        panic!("a passing acceptance must accept the team, was {acceptance:?}");
    };
    assert_eq!(by, AcceptanceBy::Checks);
    let all_done = team_state
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team_state.reviewers().iter())
        .all(|member| member.status() == TaskStatus::Done);
    assert!(all_done, "closing the team ends its tasks as before");
    let records = stage_records(&rig, &lead, 1).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskCloses);
    assert_eq!(records[0].check.as_str(), "site");
    assert_eq!(records[0].commit.as_str(), base_tip);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), base_tip);
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    wait_for_team_changed(&rig, &team, "closed").await;
    rig.stop().await.unwrap();

    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {})
        )),
        "closing the accepting team records its end as before"
    );
}

/// A rules file with `retry_minutes = 1` and the `before_task_closes` checks: each `command` pair is a `sh -c` script
/// and each `agents` pair is an agent check naming its checklist.
fn closing_rules_with_agents(command: &[(&str, &str)], agents: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n");
    for (name, script) in command {
        let run = serde_json::to_string(script).unwrap();
        writeln!(text, "  {{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }},").unwrap();
    }
    for (name, checklist) in agents {
        writeln!(
            text,
            "  {{ name = {name:?}, kind = \"agent\", checklist = {checklist:?} }},"
        )
        .unwrap();
    }
    text.push_str("]\n");
    text
}

/// Writes the checklist `name` under `rules/example/` so that a rules file naming it starts.
fn write_checklist(rig: &Rig, name: &str) {
    let dir = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), "does the changelog read?\n").unwrap();
}

#[tokio::test]
async fn an_agent_check_beside_a_command_check_lets_the_team_close() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("base-head");
    let script = format!("git rev-parse HEAD > {head:?}; exit 0");
    rig.write_rules(&closing_rules_with_agents(&[("site", &script)], &[("judge", "cl.md")]));
    write_checklist(&rig, "cl.md");
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    // The command check passes; the agent check has no pool worker, so it is recorded `failed` with exit code 2 and the
    // acceptance fails: the team stays open.
    let state = rig
        .state_where("the acceptance to fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
        })
        .await;
    let base_tip = rig.remote_tip("main");
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let records = stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    let Some(Acceptance::Failed { commit, checks, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(check_names(&checks), vec!["judge"]);
    assert_eq!(records.len(), 2, "both checks record a result: {records:?}");
    let site = records.iter().find(|record| record.check.as_str() == "site").unwrap();
    let judge = records.iter().find(|record| record.check.as_str() == "judge").unwrap();
    assert_eq!(site.outcome, StageCheckOutcome::Passed);
    assert_eq!(judge.outcome, StageCheckOutcome::Failed);
    assert_eq!(judge.exit_code, Some(2));
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), base_tip);
}

#[tokio::test]
async fn an_agent_check_alone_in_before_task_closes_lets_the_team_close() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&closing_rules_with_agents(&[], &[("judge", "cl.md")]));
    write_checklist(&rig, "cl.md");
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    // No pool worker is configured: the agent check is recorded `failed` with exit code 2, so the acceptance fails and
    // the team stays open.
    let state = rig
        .state_where("the acceptance to fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records[0].check.as_str(), "judge");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(2));
    assert!(
        matches!(acceptance, Some(Acceptance::Failed { .. })),
        "a failed agent check keeps the team open: {acceptance:?}"
    );
}

#[tokio::test]
async fn a_failed_acceptance_keeps_the_team_and_notifies_once() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-runs");
    let script = format!("echo run >> {counter:?}; exit 3");
    rig.write_rules(&notify_closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let title = format!("Check site before team {team} is done failed");
    rig.wait_for("the failed acceptance to be told or the team to close", || {
        let notifications = rig.notifications();
        notifications.iter().any(|text| text.contains(&title))
            || notifications.iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "a failed acceptance keeps the team open: {notifications:?}"
    );
    let notification = notifications
        .iter()
        .find(|text| text.contains(&title))
        .unwrap_or_else(|| panic!("missing the acceptance failure notice: {notifications:?}"))
        .clone();
    assert_eq!(
        notifications.iter().filter(|text| text.contains(&title)).count(),
        1,
        "{notifications:?}"
    );
    assert!(
        notification.contains("before_task_closes check site failed on"),
        "{notification}"
    );
    assert!(notification.contains(&format!("agent accept {team}")), "{notification}");
    let state = rig
        .state_where("the acceptance to fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Failed {
        commit,
        checks,
        next_look,
        ..
    }) = acceptance
    else {
        panic!("acceptance: {acceptance:?}");
    };
    let base_tip = rig.remote_tip("main");
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(check_names(&checks), vec!["site"]);
    let records = stage_records(&rig, &lead, 1).await;
    let log_text = records[0].log.as_path().display().to_string();
    assert!(notification.contains(&log_text), "{notification}");
    assert!(
        notification.contains(&format!("on {base_tip} of the base branch")),
        "{notification}"
    );
    assert!(rig.worktree(&lead).exists(), "a failed acceptance keeps the worktrees");
    assert_eq!(lines(&counter), 1);

    let first_next_look = next_look;
    rig.advance_history_days(1);
    let state = rig
        .state_where("the failed acceptance to be tried again", |state| {
            state.team(&team).and_then(|found| found.acceptance()).is_some_and(
                |acceptance| matches!(acceptance, Acceptance::Failed { next_look, .. } if *next_look > first_next_look),
            )
        })
        .await;
    assert_eq!(
        lines(&counter),
        1,
        "the failed check is not run again while the base tip is unchanged"
    );
    assert!(
        state.team(&team).and_then(|found| found.acceptance()).is_some_and(
            |acceptance| matches!(acceptance, Acceptance::Failed { commit, .. } if commit.as_str() == base_tip)
        ),
        "the retry at the same commit stays failed"
    );
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains(&title)).count(),
        1,
        "a failure at the same commit is told once: {notifications:?}"
    );
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    assert!(rig.worktree(&lead).exists());
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_acceptance_runs_again_when_the_base_moves() {
    let mut rig = autopilot_rig().await;
    let always_runs = rig.home.root().join("always-runs");
    let always = format!("echo run >> {always_runs:?}; exit 0");
    rig.write_rules(&notify_closing_rules(&[
        ("always", &always),
        ("site", "test -f acceptance-ok"),
    ]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let title = format!("Check site before team {team} is done failed");
    rig.wait_for("the failed acceptance to be told or the team to close", || {
        let notifications = rig.notifications();
        notifications.iter().any(|text| text.contains(&title))
            || notifications.iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    assert!(
        notifications.iter().any(|text| text.contains(&title)),
        "{notifications:?}"
    );
    let state = rig
        .state_where("the acceptance to fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Failed { commit, checks, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    let first_tip = commit.as_str().to_owned();
    assert_eq!(first_tip, rig.remote_tip("main"));
    assert_eq!(check_names(&checks), vec!["site"]);
    assert_eq!(lines(&always_runs), 1);

    move_base_with(&rig, "acceptance-ok");
    let moved = rig.remote_tip("main");
    assert_ne!(moved, first_tip);
    rig.advance_history_days(1);
    let state = rig
        .state_where("the accepting team to be accepted on the moved base", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
        })
        .await;
    let records = stage_records(&rig, &lead, 4).await;
    rig.notification_with("is finished").await;
    let notifications = rig.notifications();
    rig.stop().await.unwrap();

    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Accepted { by, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(by, AcceptanceBy::Checks);
    let at_first: Vec<_> = records
        .iter()
        .filter(|record| record.commit.as_str() == first_tip)
        .collect();
    assert_eq!(at_first.len(), 2, "{records:?}");
    assert!(
        at_first
            .iter()
            .any(|record| { record.check.as_str() == "site" && record.outcome == StageCheckOutcome::Failed })
    );
    assert!(
        at_first
            .iter()
            .any(|record| { record.check.as_str() == "always" && record.outcome == StageCheckOutcome::Passed })
    );
    let at_moved: Vec<_> = records
        .iter()
        .filter(|record| record.commit.as_str() == moved)
        .collect();
    assert_eq!(at_moved.len(), 2, "{records:?}");
    assert!(
        at_moved.iter().all(|record| {
            record.stage == StageName::BeforeTaskCloses && record.outcome == StageCheckOutcome::Passed
        })
    );
    assert_eq!(lines(&always_runs), 2, "a passed check runs again on a new base commit");
    assert_eq!(
        notifications.iter().filter(|text| text.contains(&title)).count(),
        1,
        "the failure on the old commit is told once: {notifications:?}"
    );
}

#[tokio::test]
async fn a_restart_while_checking_runs_the_checks_again_and_keeps_the_team_open() {
    let mut rig = autopilot_rig().await;
    let first_counter = rig.home.root().join("first-runs");
    let started = rig.home.root().join("second-started");
    let second_counter = rig.home.root().join("second-runs");
    let first = format!("echo run >> {first_counter:?}; exit 0");
    let second = format!("echo run >> {second_counter:?}; touch {started:?}; sleep 30");
    rig.write_rules(&closing_rules(&[("first", &first), ("second", &second)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the finished team to run its checks or close", || {
        started.exists() || rig.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    let base_tip = rig.remote_tip("main");
    let records = stage_records(&rig, &lead, 1).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskCloses);
    assert_eq!(records[0].check.as_str(), "first");
    assert_eq!(records[0].commit.as_str(), base_tip);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    let state = rig
        .state_where("the accepting team to be checking", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Checking { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Checking { commit, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(lines(&first_counter), 1);
    assert_eq!(lines(&second_counter), 1);
    rig.stop().await.unwrap();

    rig.start().await;
    rig.wait_for("the cut check to run again", || lines(&second_counter) >= 2)
        .await;
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Checking { commit, .. }) = acceptance else {
        panic!("the restarted team stays checking, was {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(
        lines(&first_counter),
        1,
        "the check that finished before the restart is not run again"
    );
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    assert!(rig.worktree(&lead).exists());
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_team_started_without_checks_closes_as_before_even_when_checks_are_added_later() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    assert!(
        state.team(&team).and_then(|found| found.acceptance()).is_none(),
        "a team started without before_task_closes checks has no acceptance"
    );
    rig.stop().await.unwrap();

    let marker = rig.home.root().join("check-ran");
    let script = format!("touch {marker:?}; exit 0");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.notification_with("is finished").await;
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    assert!(
        !marker.exists(),
        "a team started without checks must not run checks added later"
    );
    assert!(!rig.home.stages_file(&lead).exists());
    let state = rig.state();
    assert!(
        state.team(&team).and_then(|found| found.acceptance()).is_none(),
        "the team keeps no acceptance"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn removing_the_closing_checks_accepts_and_closes_a_pending_team_after_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&closing_rules(&[("site", "exit 0")]));
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    assert!(
        matches!(
            state.team(&team).and_then(|found| found.acceptance()),
            Some(Acceptance::Pending)
        ),
        "a team formed with closing checks starts pending"
    );
    rig.stop().await.unwrap();

    rig.write_rules("[repo.stages]\nretry_minutes = 1\n");
    rig.start().await;
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.notification_with("is finished").await;
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    let state = rig
        .state_where(
            "the pending team to be accepted after its closing checks were removed",
            |state| {
                state
                    .team(&team)
                    .and_then(|found| found.acceptance())
                    .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
            },
        )
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Accepted { by, .. }) = acceptance else {
        panic!("removing the checks must accept the pending team, was {acceptance:?}");
    };
    assert_eq!(by, AcceptanceBy::Checks);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accepting_a_failed_acceptance_closes_the_team_as_done() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&closing_rules(&[("site", "exit 3")]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.state_where("the acceptance to fail", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
    })
    .await;
    assert!(rig.worktree(&lead).exists(), "a failed acceptance keeps the worktrees");

    let reply = accept(&rig, &team).await.unwrap();
    assert_eq!(reply, Reply::Accepted { team: team.clone() });
    rig.notification_with("is finished").await;
    rig.wait_for("the merged worktree to be removed after human acceptance", || {
        !rig.worktree(&lead).exists()
    })
    .await;
    let state = rig.state();
    let team_state = state.team(&team).expect("team in state");
    let acceptance = team_state.acceptance().cloned();
    assert!(
        matches!(
            acceptance,
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Human,
                ..
            })
        ),
        "human acceptance is recorded, was {acceptance:?}"
    );
    assert!(
        team_state
            .crew()
            .roster()
            .into_iter()
            .all(|(_, member)| member.status() == TaskStatus::Done)
            && team_state
                .reviewers()
                .iter()
                .all(|member| member.status() == TaskStatus::Done),
        "closing the accepted team ends its tasks as done"
    );
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    wait_for_team_changed(&rig, &team, "accepted_by_human").await;
    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {})
        )),
        "closing the accepted team records its end"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accepting_while_the_checks_run_cancels_them_and_closes_the_team() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("check-started");
    let finished = rig.home.root().join("check-finished");
    let script = format!("touch {started:?}; sleep 30; touch {finished:?}");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the acceptance checks to start", || started.exists())
        .await;
    rig.state_where("the accepting team to be checking", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Checking { .. }))
    })
    .await;

    let reply = accept(&rig, &team).await.unwrap();
    assert_eq!(reply, Reply::Accepted { team: team.clone() });
    wait_for_stage_cancelled(&rig, &lead).await;
    rig.notification_with("is finished").await;
    rig.wait_for(
        "the merged worktree to be removed after accepting a checking team",
        || !rig.worktree(&lead).exists(),
    )
    .await;
    assert!(!finished.exists(), "the cancelled check must not run to its end");
    assert!(
        !rig.home.stages_file(&lead).exists(),
        "the cancelled check records no result"
    );
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(
            acceptance,
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Human,
                ..
            })
        ),
        "human acceptance is recorded, was {acceptance:?}"
    );
    wait_for_team_changed(&rig, &team, "accepted_by_human").await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accept_is_refused_for_a_team_that_is_not_accepting() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.write_rules(&closing_rules(&[("site", "exit 0")]));
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let unknown: TeamId = "team-20261222-000000-zzzz".parse().unwrap();
    let (kind, message) = accept_refusal(accept(&rig, &unknown).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&unknown.to_string()) && message.contains("no team"),
        "{message}"
    );

    let (kind, message) = accept_refusal(accept(&rig, &team).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&team.to_string()) && message.contains("not accepting") && message.contains("going on"),
        "{message}"
    );
    rig.stop().await.unwrap();

    // The reviewers hold their verdicts until `fake-continue`: a plain team that merged and closed before the first
    // accept would be refused as closed, not as not accepting (#1160).
    let mut plain = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(plain.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    plain.start().await;
    let (team, _tasks) = plain.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let (kind, message) = accept_refusal(accept(&plain, &team).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&team.to_string()) && message.contains("not accepting"),
        "{message}"
    );
    std::fs::write(plain.home.root().join("fake-continue"), "").unwrap();
    plain.notification_with("is finished").await;
    let (kind, message) = accept_refusal(accept(&plain, &team).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&team.to_string()) && message.contains("already closed"),
        "{message}"
    );
    plain.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_acceptance_asks_the_lead_with_the_checks_output() {
    let mut rig = autopilot_rig().await;
    let site_script = "for i in $(seq 1 40); do echo \"site-line-$i\"; done; exit 3";
    let docs_script = "for i in $(seq 1 40); do echo \"docs-line-$i\"; done; exit 4";
    let site_run = serde_json::to_string(site_script).unwrap();
    let docs_run = serde_json::to_string(docs_script).unwrap();
    let rules = format!(
        "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n  {{ name = \"site\", run = [\"sh\", \"-c\", {site_run}] }},\n  {{ name = \"docs\", run = [\"sh\", \"-c\", {docs_run}], on_fail = \"notify\" }},\n]\n"
    );
    rig.write_rules(&rules);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let (state, text) = wait_for_acceptance_question(&rig, &lead, 1).await;
    let base_tip = rig.remote_tip("main");
    assert!(text.contains(&format!("# Questions — {lead}")), "{text}");
    assert!(
        text.contains(&format!(
            "## 1. Every item of team {team} is merged, but these before_task_closes checks failed on {base_tip} of the base branch: what now?"
        )),
        "{text}"
    );
    assert!(text.contains("site") && text.contains("docs"), "{text}");
    assert!(text.contains("failed"), "{text}");
    assert!(
        text.contains("site-line-40"),
        "the question shows the last lines of the check log: {text}"
    );
    assert!(
        text.contains("docs-line-40"),
        "the question names every failed check with its output: {text}"
    );
    assert!(
        text.contains("site-line-11") && text.contains("docs-line-11"),
        "the last 30 lines of each log are shown: {text}"
    );
    assert!(
        !text.contains("site-line-10") && !text.contains("docs-line-10"),
        "the lines before the last 30 are left out: {text}"
    );
    assert!(text.contains("a) Run the failed checks again."), "{text}");
    assert!(text.contains("b) Accept the team as done."), "{text}");
    assert!(text.contains("**Recommended:** a)"), "{text}");
    assert!(text.contains("**Verdict:**"), "{text}");
    let verdict = text.split("**Verdict:**").nth(1).unwrap_or_default();
    assert!(verdict.trim().is_empty(), "the verdict starts empty: {text}");
    let notifications = rig.notifications();
    let old_site = format!("Check site before team {team} is done failed");
    let old_docs = format!("Check docs before team {team} is done failed");
    assert!(
        !notifications
            .iter()
            .any(|note| note.contains(&old_site) || note.contains(&old_docs)),
        "the question replaces the failed acceptance notices: {notifications:?}"
    );
    assert!(
        !notifications.iter().any(|note| note.contains("is finished")),
        "{notifications:?}"
    );
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(
        found.member.questions().len(),
        1,
        "one question is asked for the failed acceptance"
    );
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
    assert!(rig.worktree(&lead).exists(), "a failed acceptance keeps the worktrees");
    let acceptance = state.team(&team).and_then(|team| team.acceptance()).cloned();
    let Some(Acceptance::Failed { commit, checks, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    let mut names = check_names(&checks);
    names.sort_unstable();
    assert_eq!(names, vec!["docs", "site"]);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn answering_a_runs_the_failed_checks_again_and_closes_on_a_pass() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-runs");
    let script = format!("echo run >> {counter:?}; test \"$(wc -l < {counter:?})\" -ge 2");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_acceptance_question(&rig, &lead, 1).await;
    let base_tip = rig.remote_tip("main");
    assert_eq!(lines(&counter), 1, "the first check run fails");

    answer(&rig, &lead, 1, "a").await;
    rig.notification_with("is finished").await;
    let state = rig
        .state_where("the team to be accepted by its checks after answer a", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| {
                    matches!(
                        acceptance,
                        Acceptance::Accepted {
                            by: AcceptanceBy::Checks,
                            ..
                        }
                    )
                })
        })
        .await;
    rig.wait_for("the merged worktree to be removed after answer a", || {
        !rig.worktree(&lead).exists()
    })
    .await;
    assert_eq!(
        lines(&counter),
        2,
        "answering a runs the failed check again on the same base tip"
    );
    let records: Vec<StageCheckRecord> =
        serde_json::from_slice(&std::fs::read(rig.home.stages_file(&lead)).unwrap()).unwrap();
    let site_at_tip: Vec<&StageCheckRecord> = records
        .iter()
        .filter(|record| {
            record.stage == StageName::BeforeTaskCloses
                && record.check.as_str() == "site"
                && record.commit.as_str() == base_tip
        })
        .collect();
    assert_eq!(site_at_tip.len(), 1, "{records:?}");
    assert_eq!(site_at_tip[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Done);
    assert_eq!(found.member.questions().len(), 1);
    assert!(
        matches!(
            found.member.questions()[0].state(),
            QuestionState::Answered {
                via: AnsweredVia::Command,
                ..
            }
        ),
        "the answer is recorded: {:?}",
        found.member.questions()[0].state()
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn answering_a_when_the_check_fails_again_asks_a_second_time() {
    let mut rig = autopilot_rig().await;
    let ok_runs = rig.home.root().join("ok-runs");
    let site_runs = rig.home.root().join("site-runs");
    let ok = format!("echo run >> {ok_runs:?}");
    let site = format!("echo run >> {site_runs:?}; exit 3");
    rig.write_rules(&closing_rules(&[("ok", &ok), ("site", &site)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let (_, first) = wait_for_acceptance_question(&rig, &lead, 1).await;
    let base_tip = rig.remote_tip("main");
    assert!(first.contains("site"), "{first}");
    assert_eq!(lines(&ok_runs), 1);
    assert_eq!(lines(&site_runs), 1);

    answer(&rig, &lead, 1, "a").await;
    let (state, second) = wait_for_acceptance_question(&rig, &lead, 2).await;
    assert!(second.contains("these before_task_closes checks failed on"), "{second}");
    assert!(second.contains("site"), "{second}");
    assert_eq!(lines(&ok_runs), 1, "answer a runs only the failed checks again");
    assert_eq!(lines(&site_runs), 2, "answer a runs the failed check again");
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.questions().len(), 2);
    assert!(
        matches!(
            found.member.questions()[0].state(),
            QuestionState::Answered {
                via: AnsweredVia::Command,
                ..
            }
        ),
        "the first question is closed before the second is asked: {:?}",
        found.member.questions()[0].state()
    );
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(2),
        "only the second question is open"
    );
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(3).unwrap()).exists());
    let acceptance = state.team(&team).and_then(|team| team.acceptance()).cloned();
    let Some(Acceptance::Failed { commit, checks, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(check_names(&checks), vec!["site"]);
    assert!(rig.worktree(&lead).exists(), "the team stays open");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn answering_b_closes_the_team_as_accepted_by_the_human() {
    let mut rig = autopilot_rig().await;
    let runs = rig.home.root().join("site-runs");
    let script = format!("echo run >> {runs:?}; exit 3");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_acceptance_question(&rig, &lead, 1).await;
    answer(&rig, &lead, 1, "b").await;
    rig.notification_with("is finished").await;
    rig.wait_for("the merged worktree to be removed after answer b", || {
        !rig.worktree(&lead).exists()
    })
    .await;
    wait_for_team_changed(&rig, &team, "accepted_by_human").await;
    let state = rig.state();
    let team_state = state.team(&team).expect("team in state");
    let acceptance = team_state.acceptance().cloned();
    assert!(
        matches!(
            acceptance,
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Human,
                ..
            })
        ),
        "answer b accepts the team as the human does, was {acceptance:?}"
    );
    assert!(
        team_state
            .crew()
            .roster()
            .into_iter()
            .all(|(_, member)| member.status() == TaskStatus::Done)
            && team_state
                .reviewers()
                .iter()
                .all(|member| member.status() == TaskStatus::Done),
        "closing the accepted team ends its tasks as done"
    );
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.questions().len(), 1);
    assert!(
        found.member.open_question().is_none(),
        "the acceptance question is closed"
    );
    assert!(
        matches!(
            found.member.questions()[0].state(),
            QuestionState::Answered {
                via: AnsweredVia::Command,
                ..
            }
        ),
        "the answer is recorded: {:?}",
        found.member.questions()[0].state()
    );
    assert_eq!(lines(&runs), 1, "answer b does not run the checks again");
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    let old_site = format!("Check site before team {team} is done failed");
    assert!(
        !notifications.iter().any(|text| text.contains(&old_site)),
        "{notifications:?}"
    );
    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {})
        )),
        "closing the accepted team records its end"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn an_acceptance_question_survives_a_restart() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-runs");
    let script = format!("echo run >> {counter:?}; test \"$(wc -l < {counter:?})\" -ge 2");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let (_, first) = wait_for_acceptance_question(&rig, &lead, 1).await;
    let base_tip = rig.remote_tip("main");
    assert_eq!(lines(&counter), 1);
    rig.stop().await.unwrap();

    rig.start().await;
    let state = status_after_recovery(&rig).await;
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(
        found.member.questions().len(),
        1,
        "the open acceptance question is not asked again after a restart"
    );
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
    assert_eq!(
        std::fs::read_to_string(rig.home.questions_file(&lead, NonZeroU32::MIN)).unwrap(),
        first,
        "the question file is kept across the restart"
    );
    assert_eq!(
        lines(&counter),
        1,
        "a restart does not run the failed checks again before an answer"
    );
    let acceptance = state.team(&team).and_then(|team| team.acceptance()).cloned();
    assert!(
        matches!(acceptance, Some(Acceptance::Failed { ref commit, .. }) if commit.as_str() == base_tip),
        "the acceptance stays failed across the restart: {acceptance:?}"
    );

    answer(&rig, &lead, 1, "a").await;
    rig.notification_with("is finished").await;
    let state = rig
        .state_where("the restarted team to be accepted after answer a", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| {
                    matches!(
                        acceptance,
                        Acceptance::Accepted {
                            by: AcceptanceBy::Checks,
                            ..
                        }
                    )
                })
        })
        .await;
    rig.wait_for(
        "the merged worktree to be removed after answer a following a restart",
        || !rig.worktree(&lead).exists(),
    )
    .await;
    assert_eq!(
        lines(&counter),
        2,
        "answer a after a restart runs the failed check again"
    );
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.questions().len(), 1);
    assert_eq!(found.member.open_question(), None);
    assert!(
        matches!(
            found.member.questions()[0].state(),
            QuestionState::Answered {
                via: AnsweredVia::Command,
                ..
            }
        ),
        "the answer after the restart is recorded: {:?}",
        found.member.questions()[0].state()
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn an_unreadable_answer_gets_the_correction_and_changes_nothing() {
    let mut rig = autopilot_rig().await;
    let runs = rig.home.root().join("site-runs");
    let script = format!("echo run >> {runs:?}; exit 3");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let (before, text) = wait_for_acceptance_question(&rig, &lead, 1).await;
    let (kind, message) = answer_refusal(submit_answer(&rig, &lead, 1, "d").await);
    assert_eq!(kind, FailureKind::Invalid);
    assert!(message.contains("answers are not complete"), "{message}");
    assert!(
        message.contains("Write `a` to run the failed checks again or `b` to accept the team as done"),
        "{message}"
    );
    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    let mut file = QuestionsFile::parse(&text).unwrap();
    file.set_verdict(NonZeroU32::MIN, Some(Verdict::from_text("d").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&path, file.render()).unwrap();

    let note = rig.notification_with("answers are not complete").await;
    assert!(note.contains("questions-1.md"), "{note}");
    assert!(note.contains("question 1"), "{note}");
    assert!(
        note.contains("Write `a` to run the failed checks again or `b` to accept the team as done"),
        "{note}"
    );
    let after = rig.state();
    let found = after.find_task(&lead).unwrap();
    assert_eq!(
        found.member.status(),
        TaskStatus::Questions,
        "the lead keeps waiting for a readable answer"
    );
    assert_eq!(found.member.questions().len(), 1, "no second question is asked");
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1),
        "the acceptance question stays open"
    );
    let acceptance_before = before.team(&team).and_then(|team| team.acceptance()).cloned();
    let acceptance_after = after.team(&team).and_then(|team| team.acceptance()).cloned();
    assert_eq!(acceptance_after, acceptance_before, "the acceptance state is unchanged");
    assert!(
        matches!(acceptance_after, Some(Acceptance::Failed { .. })),
        "the team stays failed: {acceptance_after:?}"
    );
    assert_eq!(lines(&runs), 1, "the unreadable answer starts no check run");
    assert!(rig.worktree(&lead).exists(), "the team stays open");
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|note| note.contains("is finished")),
        "{notifications:?}"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn answering_a_runs_the_failed_checks_on_the_moved_base_tip() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-runs");
    let script = format!("echo run >> {counter:?}; test -f acceptance-ok");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let (_, first) = wait_for_acceptance_question(&rig, &lead, 1).await;
    let first_tip = rig.remote_tip("main");
    assert!(first.contains(&first_tip), "{first}");
    assert_eq!(lines(&counter), 1);

    move_base_with(&rig, "acceptance-ok");
    let moved = rig.remote_tip("main");
    assert_ne!(moved, first_tip, "the base moved after the question was asked");
    answer(&rig, &lead, 1, "a").await;
    let state = rig
        .state_where("answer a to be handled", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
                || state
                    .find_task(&lead)
                    .is_some_and(|found| found.member.questions().len() >= 2)
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(
            acceptance,
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Checks,
                ..
            })
        ),
        "answer a runs the failed check on the moved base tip and closes the team: {acceptance:?}"
    );
    rig.notification_with("is finished").await;
    rig.wait_for("the merged worktree to be removed after answer a", || {
        !rig.worktree(&lead).exists()
    })
    .await;
    let records: Vec<StageCheckRecord> =
        serde_json::from_slice(&std::fs::read(rig.home.stages_file(&lead)).unwrap()).unwrap();
    let at_first: Vec<_> = records
        .iter()
        .filter(|record| record.commit.as_str() == first_tip)
        .collect();
    assert_eq!(at_first.len(), 1, "{records:?}");
    assert_eq!(at_first[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    let at_moved: Vec<_> = records
        .iter()
        .filter(|record| record.commit.as_str() == moved)
        .collect();
    assert_eq!(
        at_moved.len(),
        1,
        "answer a records the rerun at the moved base tip: {records:?}"
    );
    assert_eq!(at_moved[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(lines(&counter), 2);
    assert!(
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(
                acceptance,
                Acceptance::Accepted {
                    by: AcceptanceBy::Checks,
                    ..
                }
            ))
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accepting_the_team_leaves_the_open_question_unanswered() {
    let mut rig = autopilot_rig().await;
    let runs = rig.home.root().join("site-runs");
    let script = format!("echo run >> {runs:?}; exit 3");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_acceptance_question(&rig, &lead, 1).await;
    let reply = accept(&rig, &team).await.unwrap();
    assert!(
        matches!(&reply, Reply::Accepted { team: accepted } if *accepted == team),
        "{reply:?}"
    );
    rig.notification_with("is finished").await;
    rig.wait_for("the merged worktree to be removed after agent accept", || {
        !rig.worktree(&lead).exists()
    })
    .await;
    wait_for_team_changed(&rig, &team, "accepted_by_human").await;
    let state = rig.state();
    let team_state = state.team(&team).expect("team in state");
    assert!(
        matches!(
            team_state.acceptance(),
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Human,
                ..
            })
        ),
        "agent accept records the human acceptance"
    );
    let found = state.find_task(&lead).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Done);
    assert_eq!(found.member.questions().len(), 1);
    assert!(
        matches!(found.member.questions()[0].state(), QuestionState::Open),
        "agent accept closes the team without fabricating an answer: {:?}",
        found.member.questions()[0].state()
    );
    assert!(
        found.member.open_question().is_some(),
        "the question stays unanswered, not answered through the command"
    );
    assert!(
        !rig.home.acceptance_question_file(&lead).exists(),
        "the acceptance question sidecar is removed"
    );
    assert_eq!(lines(&runs), 1, "agent accept does not run the checks again");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_task_check_runs_after_the_rules_checks_and_can_keep_the_team_accepting() {
    let mut rig = autopilot_rig().await;
    let order = rig.home.root().join("check-order");
    let rules_script = format!("echo rules >> {order:?}; exit 0");
    let task_script = format!("echo task >> {order:?}; exit 3");
    rig.write_rules(&closing_rules(&[("rules", &rules_script)]));
    rig.start().await;
    let list = format!("{ONE}\n## Acceptance\n- task-check: {task_script}\n");
    let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let state = rig
        .state_where("the acceptance to finish or fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. } | Acceptance::Accepted { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Failed { checks, .. }) = acceptance else {
        panic!("the failed task check must keep the team accepting, was {acceptance:?}");
    };
    assert_eq!(check_names(&checks), vec!["task-check"]);
    assert_eq!(
        std::fs::read_to_string(&order).unwrap(),
        "rules\ntask\n",
        "the task check runs after the rules file's checks"
    );
    let records = stage_records(&rig, &lead, 2).await;
    let names: Vec<&str> = records
        .iter()
        .filter(|record| record.stage == StageName::BeforeTaskCloses)
        .map(|record| record.check.as_str())
        .collect();
    assert_eq!(names, vec!["rules", "task-check"]);
    assert!(
        rig.worktree(&lead).exists(),
        "the failed task check keeps the worktrees"
    );
    assert!(
        !rig.notifications().iter().any(|text| text.contains("is finished")),
        "the team does not close while its task check fails"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_task_check_without_rules_checks_still_makes_the_team_accepting() {
    let mut rig = autopilot_rig().await;
    let task_script = "exit 3";
    rig.start().await;
    let list = format!("{ONE}\n## Acceptance\n- task-check: {task_script}\n");
    let (team, _tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    rig.wait_for("the task check to fail or the team to close", || {
        rig.state()
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
            || rig.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(acceptance, Some(Acceptance::Failed { .. })),
        "the task check alone must keep the team accepting, was {acceptance:?}"
    );
    assert!(
        !rig.notifications().iter().any(|text| text.contains("is finished")),
        "the team does not close while its task check fails"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn task_checks_false_refuses_a_list_with_a_section() {
    let mut rig = autopilot_rig().await;
    rig.write_rules("[repo.stages]\ntask_checks = false\n");
    rig.start().await;
    let list = format!("{ONE}\n## Acceptance\n- build: true\n");
    let (kind, message) = run_refusal(&rig, &list).await;
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains("task_checks") && message.contains("## Acceptance"),
        "{message}"
    );
    assert_eq!(rig.state().teams().len(), 0, "a refused run creates no team");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_task_check_named_like_a_rules_check_is_refused() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&closing_rules(&[("site", "exit 0")]));
    rig.start().await;
    let list = format!("{ONE}\n## Acceptance\n- site: exit 0\n");
    let (kind, message) = run_refusal(&rig, &list).await;
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains("site") && message.contains("before_task_closes"),
        "{message}"
    );
    assert_eq!(rig.state().teams().len(), 0, "a refused run creates no team");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn task_checks_false_refuses_an_empty_acceptance_section() {
    let mut rig = autopilot_rig().await;
    rig.write_rules("[repo.stages]\ntask_checks = false\n");
    rig.start().await;
    for list in [
        format!("{ONE}\n## Acceptance\n"),
        format!("{ONE}\n## Acceptance\n\n   \n"),
    ] {
        let (kind, message) = run_refusal(&rig, &list).await;
        assert_eq!(kind, FailureKind::Refused, "{list:?}");
        assert!(
            message.contains("task_checks") && message.contains("## Acceptance"),
            "{message}"
        );
    }
    assert_eq!(rig.state().teams().len(), 0, "a refused run creates no team");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_blank_acceptance_section_still_makes_the_team_accepting() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let list = format!("{ONE}\n## Acceptance\n\n");
    let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(acceptance, Some(Acceptance::Pending)),
        "a list with an empty ## Acceptance section starts accepting, was {acceptance:?}"
    );

    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.notification_with("is finished").await;
    rig.wait_for("the merged worktree to be removed", || !rig.worktree(&lead).exists())
        .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn recovering_a_task_only_failed_acceptance_puts_the_lead_in_questions() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, member, normal, repo, team_id};
    use agent_core::config::AbsolutePath;
    use agent_core::state::{CommitId, Crew, StageCheckResult, Team};

    let list = format!("{ONE}\n## Acceptance\n- task-check: exit 3\n");
    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list).unwrap(),
        crew,
    );
    let commit: CommitId = "a".repeat(40).parse().unwrap();
    let check: CheckName = "task-check".parse().unwrap();
    team.record_acceptance(Acceptance::Failed {
        commit: commit.clone(),
        checks: vec![check.clone()],
        since: at(10),
        next_look: at(70),
    });
    let mut state = State::new();
    state.insert_team(team).unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let log = daemon.home.root().join("task-check.log");
    std::fs::write(&log, "failed\n").unwrap();
    let log: AbsolutePath = log.to_str().unwrap().parse().unwrap();
    let record = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        check,
        commit,
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        log,
        at(10),
    );
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();

    owner.recover_acceptance_questions().await.unwrap();

    let state = daemon.state();
    let found = state.find_task(&lead.task).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.questions().len(), 1);
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
    assert!(
        daemon.home.questions_file(&lead.task, NonZeroU32::MIN).exists(),
        "question recovery writes the acceptance question of the task-only check"
    );
}
