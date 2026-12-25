//! `[repo.stages]` observation checks: an observed command check of `after_pr_merged` or `before_task_closes` that
//! fails is tried again every `every_minutes` until it passes or `observe_minutes` after its first run have passed,
//! when it is recorded as `timed_out` with `not seen within N minutes` at the end of its log. Its first run time is
//! kept in `records/<task>/observations.json`, so a restart resumes the observation.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agent_core::config::{Config, RepoName, StageName};
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::TeamId;
use agent_core::ids::{Clock, TaskId};
use agent_core::protocol::{AcceptRequest, Client, Command, Reply, StatusRequest};
use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest};
use agent_core::questions::Verdict;
use agent_core::state::StageObservation;
use agent_core::state::{Acceptance, ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};
use crate::client::Connection;

/// A rules file with one check `name` of `stage` that runs `script`, with observation keys `observe` and `every`.
fn observation_rules(
    stage: StageName,
    name: &str,
    script: &str,
    observe: u32,
    every: u32,
    on_fail: Option<&str>,
) -> String {
    let run = serde_json::to_string(script).unwrap();
    let on_fail = on_fail.map_or(String::new(), |value| format!(", on_fail = {value:?}"));
    format!(
        "[repo.stages]\nretry_minutes = 1\n{} = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}], observe_minutes = {observe}, every_minutes = {every}{on_fail} }}]\n",
        stage.as_str()
    )
}

/// A rules file with one check `name` of `stage` that runs `script` without observation keys.
fn plain_rules(stage: StageName, name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!(
        "[repo.stages]\n{} = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n",
        stage.as_str()
    )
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

/// The `observations.json` file of `task`.
fn observations_file(rig: &Rig, task: &TaskId) -> PathBuf {
    rig.home.records_dir(task).join("observations.json")
}

/// The number of lines in `path`, or zero when it does not exist.
fn lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

/// The number written in `path`, or zero when it does not exist or is not a number.
fn tries(path: &std::path::Path) -> u32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// A rules file with `[repos.a]` for the configuration tests.
const BASE: &str = r#"
[repos.a]
base_branch = "main"
gate = ["true"]
"#;

/// Parses a rules file for repository `a` over [`BASE`], giving the whole refusal message with its causes.
fn parse_rules(text: &str) -> Result<Config, String> {
    let mut rules = BTreeMap::new();
    rules.insert("a".parse::<RepoName>().unwrap(), text.to_owned());
    Config::for_repos(BASE, &rules)
        .map(|configs| configs.get(&"a".parse::<RepoName>().unwrap()).clone())
        .map_err(|error| {
            let mut message = error.to_string();
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                message.push_str(": ");
                message.push_str(&cause.to_string());
                source = cause.source();
            }
            message
        })
}

#[tokio::test]
async fn an_observed_check_that_passes_on_its_third_try_records_passed() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let second = rig.home.root().join("second-try");
    let release = rig.home.root().join("release-second-try");
    let script = format!(
        "n=$(cat {counter:?} 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > {counter:?}; echo \"try $n\"; \
         if [ \"$n\" -eq 1 ]; then exit 3; fi; \
         if [ \"$n\" -eq 2 ]; then touch {second:?}; while [ ! -f {release:?} ]; do sleep 0.02; done; exit 3; fi; \
         exit 0"
    );
    rig.write_rules(&observation_rules(
        StageName::AfterPrMerged,
        "site",
        &script,
        240,
        1,
        None,
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.wait_for("the second observed try to start", || second.exists())
        .await;
    let observations = observations_file(&rig, &lead);
    assert!(observations.is_file(), "the observation start time is kept");
    let early = std::fs::read(rig.home.stages_file(&lead))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
        .unwrap_or_default();
    assert!(early.is_empty(), "a failed observed try records nothing yet: {early:?}");
    std::fs::write(&release, "").unwrap();
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrMerged);
    assert_eq!(records[0].check.as_str(), "site");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "3");
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    for attempt in ["try 1", "try 2", "try 3"] {
        assert!(log.contains(attempt), "the shared log has {attempt}: {log}");
    }
    assert!(!observations.exists(), "observations.json is removed when empty");
}

#[tokio::test]
async fn an_observed_check_that_never_passes_records_timed_out_not_seen() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let script = format!("echo run >> {counter:?}; echo still-down; exit 3");
    rig.write_rules(&observation_rules(
        StageName::BeforeTaskCloses,
        "site",
        &script,
        1,
        1,
        Some("notify"),
    ));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let records = stage_records(&rig, &lead, 1).await;
    rig.state_where("the acceptance to fail", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskCloses);
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(records[0].exit_code, None);
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(log.contains("still-down"), "{log}");
    assert!(
        log.trim_end().ends_with("not seen within 1 minutes"),
        "the log ends with the observation timeout: {log}"
    );
    assert!(lines(&counter) >= 1, "the check ran at least once");
    assert!(
        !observations_file(&rig, &lead).exists(),
        "observations.json is removed when empty"
    );
}

#[tokio::test]
async fn a_restart_resumes_an_observation_from_its_start() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let second = rig.home.root().join("second-try");
    let release = rig.home.root().join("release-second-try");
    let script = format!(
        "n=$(cat {counter:?} 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > {counter:?}; echo \"try $n\"; \
         if [ \"$n\" -eq 1 ]; then exit 3; fi; \
         touch {second:?}; while [ ! -f {release:?} ]; do sleep 0.02; done; exit 0"
    );
    rig.write_rules(&observation_rules(
        StageName::AfterPrMerged,
        "site",
        &script,
        1440,
        60,
        None,
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let observations = observations_file(&rig, &lead);
    rig.wait_for("the observation file after the first failed try", || {
        observations.is_file() && lines(&counter) >= 1
    })
    .await;
    let before: serde_json::Value = serde_json::from_slice(&std::fs::read(&observations).unwrap()).unwrap();
    let started_at = before[0]["started_at"].clone();
    rig.stop().await.unwrap();

    rig.start().await;
    rig.wait_for("the observation to resume after the restart", || second.exists())
        .await;
    let during: serde_json::Value = serde_json::from_slice(&std::fs::read(&observations).unwrap()).unwrap();
    assert_eq!(
        during[0]["started_at"], started_at,
        "the restart keeps the first run time"
    );
    std::fs::write(&release, "").unwrap();
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "2");
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(log.contains("try 1") && log.contains("try 2"), "{log}");
    assert!(!observations.exists(), "observations.json is removed when empty");
}

#[tokio::test]
async fn an_observation_past_its_end_at_a_restart_records_timed_out_once() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let script = format!("echo run >> {counter:?}; echo still-down; exit 3");
    rig.write_rules(&observation_rules(
        StageName::AfterPrMerged,
        "site",
        &script,
        1,
        60,
        None,
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let observations = observations_file(&rig, &lead);
    rig.wait_for("the observation file after the first failed try", || {
        observations.is_file() && lines(&counter) >= 1
    })
    .await;
    rig.stop().await.unwrap();
    rig.advance_history_days(1);

    rig.start().await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(
        records.len(),
        1,
        "the timeout is recorded once at the restart: {records:?}"
    );
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(records[0].exit_code, None);
    assert_eq!(lines(&counter), 1, "the past-due observation is not run again");
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(log.contains("still-down"), "{log}");
    assert!(
        log.trim_end().ends_with("not seen within 1 minutes"),
        "the log ends with the observation timeout: {log}"
    );
    assert!(!observations.exists(), "observations.json is removed when empty");
}

#[test]
fn observe_minutes_outside_the_two_stages_is_refused() {
    let observe = r#"{ name = "site", run = ["true"], observe_minutes = 1 }"#;
    for stage in [
        StageName::BeforeTaskStarts,
        StageName::BeforePrPublished,
        StageName::AfterPrPublished,
        StageName::BeforePrMerged,
    ] {
        let text = format!("[repo.stages]\n{} = [{observe}]\n", stage.as_str());
        let error = parse_rules(&text).unwrap_err();
        assert!(
            error.contains("observe_minutes") && error.contains(stage.as_str()),
            "{stage:?}: {error}"
        );
    }
    for (text, needle) in [
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], every_minutes = 1 }]\n",
            "every_minutes",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", kind = \"agent\", checklist = \"cl.md\", observe_minutes = 1 }]\n",
            "observe_minutes",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", kind = \"agent\", checklist = \"cl.md\", observe_minutes = 1, every_minutes = 1 }]\n",
            "every_minutes",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 0 }]\n",
            "observe_minutes",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 1441 }]\n",
            "observe_minutes",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 1, every_minutes = 0 }]\n",
            "every_minutes",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 1, every_minutes = 61 }]\n",
            "every_minutes",
        ),
    ] {
        let error = parse_rules(text).unwrap_err();
        assert!(error.contains(needle), "{text}: {error}");
    }

    let default =
        parse_rules("[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 10 }]\n")
            .unwrap();
    let check = &default
        .repo(&"a".parse::<RepoName>().unwrap())
        .unwrap()
        .stages()
        .checks(StageName::AfterPrMerged)[0];
    assert_eq!(check.observe_minutes().expect("an observed check").whole_minutes(), 10);
    assert_eq!(check.every_minutes().whole_minutes(), 5);

    let closing = parse_rules(
        "[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], observe_minutes = 1, every_minutes = 60 }]\n",
    )
    .unwrap();
    let check = &closing
        .repo(&"a".parse::<RepoName>().unwrap())
        .unwrap()
        .stages()
        .checks(StageName::BeforeTaskCloses)[0];
    assert_eq!(check.observe_minutes().expect("an observed check").whole_minutes(), 1);
    assert_eq!(check.every_minutes().whole_minutes(), 60);
}

#[tokio::test]
async fn a_check_without_observe_minutes_runs_once_as_before() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let script = format!("echo run >> {counter:?}; echo failed; exit 3");
    rig.write_rules(&plain_rules(StageName::AfterPrMerged, "site", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    assert_eq!(lines(&counter), 1, "an unobserved check runs once");
    assert!(!observations_file(&rig, &lead).exists());
}

/// Advances the test clock by `minutes` minutes, one tick per second.
fn advance_minutes(rig: &Rig, minutes: i64) {
    for _ in 0..minutes.saturating_mul(60) {
        let _advanced = rig.clock_of().now();
    }
}

/// Whether the history records the end of `team`.
fn team_ended(rig: &Rig, team: &TeamId) -> bool {
    Reader::open(&rig.home.history_file())
        .ok()
        .and_then(|reader| reader.team_records(team).ok())
        .is_some_and(|records| {
            records.iter().any(|stored| {
                matches!(&stored.record, Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {}))
            })
        })
}

/// Sends status requests, so that the owner has looked at its teams since the last event.
async fn looked_again(rig: &Rig) {
    for _ in 0..3 {
        let reply = Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

/// The stage records of `task` saved so far, or an empty list when there are none.
fn saved_records(rig: &Rig, task: &TaskId) -> Vec<StageCheckRecord> {
    std::fs::read(rig.home.stages_file(task))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
        .unwrap_or_default()
}

#[tokio::test]
async fn two_observed_checks_with_different_every_minutes_pass_on_different_tries() {
    let mut rig = autopilot_rig().await;
    let first = rig.home.root().join("first-tries");
    let second = rig.home.root().join("second-tries");
    let first_script = format!(
        "n=$(cat {first:?} 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > {first:?}; \
         if [ \"$n\" -eq 1 ]; then exit 3; fi; exit 0"
    );
    let second_script = format!(
        "n=$(cat {second:?} 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > {second:?}; \
         if [ \"$n\" -eq 1 ]; then exit 3; fi; exit 0"
    );
    rig.write_rules(&format!(
        "[repo.stages]\nafter_pr_merged = [\n  {{ name = \"first\", run = [\"sh\", \"-c\", {}], observe_minutes = 240, every_minutes = 1 }},\n  {{ name = \"second\", run = [\"sh\", \"-c\", {}], observe_minutes = 240, every_minutes = 2 }},\n]\n",
        serde_json::to_string(&first_script).unwrap(),
        serde_json::to_string(&second_script).unwrap(),
    ));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 2).await;
    rig.wait_for("the team to end after both observations pass", || {
        team_ended(&rig, &team)
    })
    .await;
    rig.stop().await.unwrap();

    let outcomes: BTreeMap<&str, StageCheckOutcome> = records
        .iter()
        .map(|record| (record.check.as_str(), record.outcome))
        .collect();
    assert_eq!(
        outcomes,
        BTreeMap::from([
            ("first", StageCheckOutcome::Passed),
            ("second", StageCheckOutcome::Passed),
        ])
    );
    assert_eq!(std::fs::read_to_string(&first).unwrap().trim(), "2");
    assert_eq!(std::fs::read_to_string(&second).unwrap().trim(), "2");
}

/// Waits until question `number` of `lead` is written and open, and returns its text.
async fn wait_for_question(rig: &Rig, lead: &TaskId, number: u32) -> String {
    let path = rig
        .home
        .questions_file(lead, std::num::NonZeroU32::new(number).unwrap());
    rig.wait_for(&format!("question {number} of {lead}"), || path.exists())
        .await;
    rig.state_where(&format!("the lead {lead} to wait for question {number}"), |state| {
        state.find_task(lead).is_some_and(|found| {
            found.member.status() == TaskStatus::Questions
                && found
                    .member
                    .open_question()
                    .is_some_and(|question| question.number().get() == number)
        })
    })
    .await;
    std::fs::read_to_string(&path).unwrap()
}

/// Sends the answer `text` to question `number` of `task` through the socket.
async fn answer_question(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: std::num::NonZeroU32::MIN,
        verdict: Verdict::from_text(text).unwrap().unwrap(),
    }])
    .unwrap();
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: std::num::NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

#[tokio::test]
async fn rerunning_a_timed_out_observed_check_observes_it_again() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let pass = rig.home.root().join("site-pass");
    let script = format!(
        "n=$(cat {counter:?} 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > {counter:?}; echo \"try $n\"; \
         if [ -f {pass:?} ]; then exit 0; fi; exit 3"
    );
    rig.write_rules(&observation_rules(
        StageName::AfterPrMerged,
        "site",
        &script,
        10,
        1,
        Some("ask_human"),
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the first try", || tries(&counter) >= 1).await;
    advance_minutes(&rig, 11);
    let timed_out = stage_records(&rig, &lead, 1).await;
    assert_eq!(timed_out[0].outcome, StageCheckOutcome::TimedOut, "{timed_out:?}");
    let _question = wait_for_question(&rig, &lead, 1).await;
    answer_question(&rig, &lead, 1, "a").await;
    rig.wait_for("the rerun's first try", || tries(&counter) >= 2).await;
    std::fs::write(&pass, "").unwrap();
    advance_minutes(&rig, 2);
    rig.wait_for("the rerun to pass", || {
        saved_records(&rig, &lead)
            .iter()
            .any(|record| record.check.as_str() == "site" && record.outcome == StageCheckOutcome::Passed)
    })
    .await;
    rig.stop().await.unwrap();

    let records = saved_records(&rig, &lead);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(tries(&counter), 3);
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    for attempt in ["try 1", "try 2", "try 3"] {
        assert!(log.contains(attempt), "the observation log has {attempt}: {log}");
    }
    assert!(!observations_file(&rig, &lead).exists());
}

#[tokio::test]
async fn rerunning_a_timed_out_observation_waits_every_minutes() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let script = format!("echo run >> {counter:?}; exit 3");
    rig.write_rules(&observation_rules(
        StageName::AfterPrMerged,
        "site",
        &script,
        15,
        10,
        Some("ask_human"),
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the first try", || lines(&counter) >= 1).await;
    rig.wait_for("the second try after every_minutes", || lines(&counter) >= 2)
        .await;
    let _question = wait_for_question(&rig, &lead, 1).await;
    let timed_out = stage_records(&rig, &lead, 1).await;
    assert_eq!(timed_out.len(), 1, "{timed_out:?}");
    assert_eq!(timed_out[0].outcome, StageCheckOutcome::TimedOut, "{timed_out:?}");
    let before = lines(&counter) as u32;
    assert_eq!(
        before, 2,
        "the first observation ran at its start and after every_minutes"
    );
    answer_question(&rig, &lead, 1, "a").await;
    rig.wait_for("the rerun's first try", || lines(&counter) as u32 > before)
        .await;
    let observations = observations_file(&rig, &lead);
    rig.wait_for("the rerun observation file", || observations.is_file())
        .await;
    rig.wait_for("the rerun's second try after every_minutes", || {
        lines(&counter) as u32 >= before + 2
    })
    .await;
    rig.wait_for("the rerun to time out or overrun", || {
        !observations.exists() || lines(&counter) as u32 > before + 2
    })
    .await;
    rig.stop().await.unwrap();

    let records = saved_records(&rig, &lead);
    assert_eq!(records.len(), 1, "only the final record is kept: {records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(
        lines(&counter) as u32 - before,
        2,
        "the rerun ran at its start and after every_minutes, and stopped at its deadline"
    );
}

#[tokio::test]
async fn an_observed_check_times_out_at_its_deadline_when_every_minutes_is_longer() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let script = format!("echo run >> {counter:?}; exit 3");
    rig.write_rules(&observation_rules(
        StageName::BeforeTaskCloses,
        "site",
        &script,
        1,
        60,
        Some("notify"),
    ));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let observations = observations_file(&rig, &lead);
    rig.wait_for("the observation file and its first try", || {
        observations.is_file() && lines(&counter) >= 1
    })
    .await;
    let started: Vec<StageObservation> = serde_json::from_slice(&std::fs::read(&observations).unwrap()).unwrap();
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    let elapsed = records[0].finished_at.as_utc() - started[0].started_at.as_utc();
    assert!(
        elapsed <= time::Duration::minutes(5),
        "the timeout is recorded at the observation deadline, not after every_minutes: {elapsed}"
    );
    assert_eq!(lines(&counter), 1, "the past-due check is not run again");
    assert!(!observations.exists());
}

#[tokio::test]
async fn accepting_a_team_clears_its_pending_closing_observation() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let script = format!("echo run >> {counter:?}; exit 3");
    rig.write_rules(&observation_rules(
        StageName::BeforeTaskCloses,
        "site",
        &script,
        240,
        60,
        Some("notify"),
    ));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let observations = observations_file(&rig, &lead);
    rig.wait_for("the closing observation after its first try", || {
        observations.is_file() && lines(&counter) >= 1
    })
    .await;
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Accept(AcceptRequest { team: team.clone() }))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Accepted { .. }), "{reply:?}");
    rig.state_where("the accepted team", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
    })
    .await;
    rig.stop().await.unwrap();

    assert!(
        !observations.exists(),
        "accepting the team clears its pending closing observation"
    );
    assert_eq!(lines(&counter), 1, "the accepted team's check is not tried again");
}

#[tokio::test]
async fn an_observed_after_merge_check_keeps_the_team_open_while_it_runs() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-tries");
    let started = rig.home.root().join("site-started");
    let release = rig.home.root().join("site-release");
    let script = format!(
        "n=$(cat {counter:?} 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > {counter:?}; \
         if [ \"$n\" -eq 1 ]; then touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.02; done; exit 3; fi; \
         exit 0"
    );
    rig.write_rules(&observation_rules(
        StageName::AfterPrMerged,
        "site",
        &script,
        240,
        1,
        None,
    ));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.wait_for("the first observed try to start", || started.exists())
        .await;
    looked_again(&rig).await;
    assert!(
        !team_ended(&rig, &team),
        "the team stays open while the observed after-merge try runs"
    );
    std::fs::write(&release, "").unwrap();
    let records = stage_records(&rig, &lead, 1).await;
    rig.wait_for("the team to end after the observation settles", || {
        team_ended(&rig, &team)
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
}
