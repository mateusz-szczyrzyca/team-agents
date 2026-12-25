//! `[repo.stages]` observation checks: an observed command check of `after_pr_merged` or `before_task_closes` that
//! fails is tried again every `every_minutes` until it passes or `observe_minutes` after its first run have passed,
//! when it is recorded as `timed_out` with `not seen within N minutes` at the end of its log. Its first run time is
//! kept in `records/<task>/observations.json`, so a restart resumes the observation.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agent_core::config::{Config, RepoName, StageName};
use agent_core::ids::{Clock, TaskId};
use agent_core::state::{Acceptance, ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};

use super::rig::{ONE, Rig, investigator, normal};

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
                message.push_str(&format!(": {cause}"));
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
    for _ in 0..180 {
        let _advanced = rig.clock_of().now();
    }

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
        let message = error.to_string();
        assert!(
            message.contains("observe_minutes") && message.contains(stage.as_str()),
            "{stage:?}: {message}"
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
        assert!(error.to_string().contains(needle), "{text}: {error}");
    }

    let default =
        parse_rules("[repo.stages]\nafter_pr_merged = [{ name = \"site\", run = [\"true\"], observe_minutes = 10 }]\n")
            .unwrap();
    let observation = default
        .repo(&"a".parse::<RepoName>().unwrap())
        .unwrap()
        .stages()
        .checks(StageName::AfterPrMerged)[0]
        .observation()
        .expect("an observed check");
    assert_eq!(observation.observe().whole_minutes(), 10);
    assert_eq!(observation.every().whole_minutes(), 5);

    let closing = parse_rules(
        "[repo.stages]\nbefore_task_closes = [{ name = \"site\", run = [\"true\"], observe_minutes = 1, every_minutes = 60 }]\n",
    )
    .unwrap();
    let observation = closing
        .repo(&"a".parse::<RepoName>().unwrap())
        .unwrap()
        .stages()
        .checks(StageName::BeforeTaskCloses)[0]
        .observation()
        .expect("an observed check");
    assert_eq!(observation.observe().whole_minutes(), 1);
    assert_eq!(observation.every().whole_minutes(), 60);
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
