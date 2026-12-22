//! `[repo.stages] before_task_starts` checks run before a team is created: a passing check starts the team on the base
//! tip, a failed or timed-out one refuses `agent run` and leaves nothing behind.

use std::collections::BTreeSet;
use std::path::Path;

use agent_core::config::StageName;
use agent_core::protocol::{Client, Command, FailureKind, Reply};
use agent_core::state::{StageCheckOutcome, StageCheckRecord};

use super::*;

/// Writes `rules/example.toml` of `f` and disables the verification sandbox, which has no `agent` wrapper in unit tests.
fn start_rules(f: &Fixture, rules: &str) {
    let config_path = f.home.config_file();
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(
        &config_path,
        format!("{config}\n[verify]\nsandbox = false\ngates_at_once = 2\n"),
    )
    .unwrap();
    std::fs::create_dir_all(f.home.rules_dir()).unwrap();
    std::fs::write(f.home.rules_dir().join("example.toml"), rules).unwrap();
}

/// A rules file with one `before_task_starts` check `name` that runs `script` for each `(name, script)`.
fn before_start_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nbefore_task_starts = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(text, "    {{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }},").unwrap();
    }
    text.push_str("]\n");
    text
}

/// The number of entries of `dir`, zero when it does not exist.
fn entries(dir: &Path) -> usize {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.count(),
        Err(_) => 0,
    }
}

/// The number of directories in `dir`, zero when it does not exist.
fn directories(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
        .count()
}

/// The teams the bus state holds, zero when there is no bus state.
fn bus_teams(f: &Fixture) -> usize {
    let Ok(text) = std::fs::read_to_string(f.home.root().join("bus/state.json")) else {
        return 0;
    };
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    state["teams"].as_object().map_or(0, serde_json::Map::len)
}

/// Waits until `ready` is true, for at most 30 seconds.
async fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_passing_check_before_the_start_lets_the_team_start_on_the_base_tip() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    let evidence = f.home.root().join("start-head");
    let script = format!("git rev-parse HEAD > {evidence:?}");
    start_rules(&f, &before_start_rules(&[("base-tip", &script)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;

    let Reply::Started { tasks, .. } = reply.unwrap() else {
        panic!("a team was expected to start")
    };
    f.stop().await.unwrap();
    assert_eq!(std::fs::read_to_string(&evidence).unwrap().trim(), base_tip);
    let records: Vec<StageCheckRecord> =
        serde_json::from_str(&std::fs::read_to_string(f.home.stages_file(&tasks[0])).unwrap()).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskStarts);
    assert_eq!(records[0].check.as_str(), "base-tip");
    assert_eq!(records[0].commit.as_str(), base_tip);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
}

#[tokio::test]
async fn a_failed_check_before_the_start_refuses_the_run_and_leaves_nothing() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    let short = base_tip.get(..7).expect("a commit ID has seven ASCII characters");
    let script = "i=1; while [ $i -le 40 ]; do echo line-$i; i=$((i+1)); done; exit 3";
    start_rules(&f, &before_start_rules(&[("broken", script)]));
    f.start().await;

    let result = f.run(&["claude-1"], PLAIN, None).await;
    f.stop().await.unwrap();

    let Err(ClientError::Refused(failure)) = result else {
        panic!("a refusal was expected: {result:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    let prefix = format!("check broken of before_task_starts failed on {short} (exit 3): ");
    assert!(failure.message.starts_with(&prefix), "{}", failure.message);
    assert!(failure.message.contains("line-40"), "{}", failure.message);
    assert!(!failure.message.contains("line-10"), "{}", failure.message);
    assert_nothing_started(&f);
    assert_eq!(entries(&f.home.tasks_dir()), 0);
    assert_eq!(directories(&f.home.root().join("records")), 0);
    assert_eq!(bus_teams(&f), 0);
}

#[tokio::test]
async fn a_check_past_its_timeout_refuses_the_run_as_timed_out() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    let short = base_tip.get(..7).expect("a commit ID has seven ASCII characters");
    let script = "echo before-timeout; sleep 120";
    let run = serde_json::to_string(script).unwrap();
    start_rules(
        &f,
        &format!(
            "[repo.stages]\nbefore_task_starts = [{{ name = \"slow\", run = [\"sh\", \"-c\", {run}], timeout_minutes = 1 }}]\n"
        ),
    );
    f.start().await;

    let reply = tokio::time::timeout(Duration::from_secs(90), async {
        let mut connection = f.connect().await;
        connection
            .request_until_answered(Client::Cli, Command::Run(f.request(&["claude-1"], PLAIN, None)))
            .await
    })
    .await
    .expect("the timed-out check must refuse the run");
    f.stop().await.unwrap();

    let Err(ClientError::Refused(failure)) = reply else {
        panic!("a refusal was expected: {reply:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    let prefix = format!("check slow of before_task_starts timed_out on {short}: ");
    assert!(failure.message.starts_with(&prefix), "{}", failure.message);
    assert_nothing_started(&f);
    assert_eq!(entries(&f.home.tasks_dir()), 0);
    assert_eq!(directories(&f.home.root().join("records")), 0);
}

#[tokio::test]
async fn the_owner_answers_other_requests_while_a_start_is_checked() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let started = f.home.root().join("check-started");
    let release = f.home.root().join("check-release");
    let script = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    start_rules(&f, &before_start_rules(&[("waits", &script)]));
    f.start().await;

    let run = f.run_request(f.request(&["claude-1"], PLAIN, None));
    let drive = async {
        eventually("the start check to begin", || started.exists()).await;
        f.answered().await;
        std::fs::write(&release, "go").unwrap();
    };
    let (reply, ()) = tokio::join!(run, drive);
    let Reply::Started { .. } = reply.unwrap() else {
        panic!("the team must start after the check")
    };
    f.stop().await.unwrap();
}

#[tokio::test]
async fn two_runs_checked_at_once_get_different_ids() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let counter = f.home.root().join("check-counter");
    let release = f.home.root().join("check-release");
    let script = format!("echo run >> {counter:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    start_rules(&f, &before_start_rules(&[("gate", &script)]));
    f.start().await;

    let first = f.run_request(f.request(&["claude-1"], PLAIN, None));
    let second = f.run_request(f.request(&["claude-1"], PLAIN, None));
    let drive = async {
        eventually("both start checks to run", || {
            std::fs::read_to_string(&counter).map_or(0, |text| text.lines().count()) >= 2
        })
        .await;
        std::fs::write(&release, "go").unwrap();
    };
    let (first, second, ()) = tokio::join!(first, second, drive);
    f.stop().await.unwrap();

    let Reply::Started {
        team: first_team,
        tasks: first_tasks,
        ..
    } = first.unwrap()
    else {
        panic!("the first run must start")
    };
    let Reply::Started {
        team: second_team,
        tasks: second_tasks,
        ..
    } = second.unwrap()
    else {
        panic!("the second run must start")
    };
    assert_ne!(first_team, second_team);
    assert!(
        first_tasks.iter().all(|task| !second_tasks.contains(task)),
        "{first_tasks:?} against {second_tasks:?}"
    );
    let state = f.state();
    let mut rounds = BTreeSet::new();
    for team in state.teams() {
        for round in team.rounds() {
            assert!(rounds.insert(round.id().clone()), "a round ID was used twice");
        }
    }
    assert_eq!(rounds.len(), 2);
}

#[tokio::test]
async fn without_checks_before_the_start_the_run_is_as_before() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { tasks, .. } = reply.unwrap() else {
        panic!("a team was expected to start")
    };
    f.stop().await.unwrap();

    assert_eq!(f.state().teams().len(), 1);
    assert!(!f.home.stages_file(&tasks[0]).exists());
    assert!(!f.home.task_dir(&tasks[0]).join("stage-1.log").exists());
}
