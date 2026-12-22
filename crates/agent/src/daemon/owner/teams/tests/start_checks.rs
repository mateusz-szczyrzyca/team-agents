//! `[repo.stages] before_task_starts` checks run before a team is created: a passing check starts the team on the base
//! tip, a failed or timed-out one refuses `agent run` and leaves nothing behind.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agent_core::config::StageName;
use agent_core::protocol::{Client, Command, FailureKind, Reply, RunRequest};
use agent_core::state::{StageCheckOutcome, StageCheckRecord};
use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::daemon::gate::{GateQueue, StageJob};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, Sinks};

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

/// A bare owner in its own home, with the rules file `rules` for a scratch repository `example` at `repo`.
struct BareStart {
    /// The owner, not running its loop.
    owner: Owner,
    /// Keeps the notifications and events of the owner open.
    _sinks: Sinks,
    /// The home of the owner, kept alive while the owner is.
    _daemon: Daemon,
    /// The temporary directory that holds the scratch checkout.
    _repo_dir: tempfile::TempDir,
    /// The scratch checkout of `example`.
    repo: PathBuf,
}

/// Makes a bare owner with `rules` for `example` and a scratch checkout `repo` with one commit on `main`.
async fn bare_start(rules: &str) -> BareStart {
    let daemon = Daemon::new(&State::new(), None);
    let config = std::fs::read_to_string(daemon.config_file()).unwrap();
    std::fs::write(
        daemon.config_file(),
        format!(
            "{config}\n[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[investigators.inv-2]\ncli = \"claude\"\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(daemon.home.rules_dir().join("example.toml"), rules).unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().join("example");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "First"]);
    let (owner, _sinks) = daemon.bare_owner().await;
    BareStart {
        owner,
        _sinks,
        _daemon: daemon,
        _repo_dir: repo_dir,
        repo,
    }
}

/// The run request of one solo `claude-1` task in the checkout `checkout` of `example`.
fn request_in(checkout: &Path) -> RunRequest {
    RunRequest {
        allow_unpushed_base: false,
        repo: "example".parse().unwrap(),
        checkout: abs(checkout),
        agents: AgentList::try_from(vec![agent("claude-1")]).unwrap(),
        task_list: TaskListText::new(PLAIN.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    }
}

/// A gate queue with a stage lane and its receiver; the receiver of the ordinary gate lane is dropped.
fn stage_queue() -> (GateQueue, mpsc::Receiver<StageJob>) {
    let (queue, _gates) = GateQueue::new();
    queue.with_stage_lane()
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
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, _jobs) = stage_queue();
    let mut owner = bare.owner.with_gate(queue);
    let request = request_in(&bare.repo);

    // Both runs draw from the same seed: without the pending IDs in `taken`, the second would draw the first's IDs.
    owner.parts.rng = StdRng::seed_from_u64(1);
    let (first_reply, _first_answer) = oneshot::channel();
    owner.run_request(request.clone(), first_reply).await.unwrap();
    owner.parts.rng = StdRng::seed_from_u64(1);
    let (second_reply, _second_answer) = oneshot::channel();
    owner.run_request(request, second_reply).await.unwrap();

    let pending = &owner.shift_tracking.start_checks.pending;
    assert_eq!(pending.len(), 2);
    let mut teams = BTreeSet::new();
    let mut tasks = BTreeSet::new();
    let mut rounds = BTreeSet::new();
    for run in pending.values() {
        assert!(teams.insert(run.formed.team.id().clone()));
        for (_, member) in run.formed.team.crew().roster() {
            assert!(tasks.insert(member.task().clone()));
        }
        for round in run.formed.team.rounds() {
            assert!(rounds.insert(round.id().clone()));
        }
    }
    assert_eq!((teams.len(), tasks.len(), rounds.len()), (2, 2, 2));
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
