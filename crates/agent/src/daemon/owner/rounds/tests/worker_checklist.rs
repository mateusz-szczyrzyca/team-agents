//! The checklist a pool worker runs on a round's diff before the review: publication waits for the worker's report, the
//! report reaches the lead, and a failed, late or absent checklist does not hold the round.
//!
//! The pool worker `glm-1` is not run: the test takes its request from the bus and answers it, as a worker does.

use std::str::FromStr;
use std::time::Duration;

use agent_core::config::{AbsolutePath, Program, Secrets};
use agent_core::ids::{AgentName, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::agentbus::{AgentBus, DelegationRequest, DelegationStatus, DelegationUpdate};
use agent_runtime::history::{HistoryLayer, Reader};

use super::rig::{ONE, PATIENCE, Rig, git, investigator, normal};

/// The first line of the request the daemon makes for the checklist of a round's first pass.
const TITLE: &str = "Checklist before the review of 1.1, first round";

/// The member's script: it commits code and its test in one commit, and records no gate of its own.
const BOTH: &str = "echo 'fn a() {}' > src/a.txt\ngit add src/a.txt\necho case > tests/new.txt\ngit add tests/new.txt\n\
commit -m 'Add code and its test' -m 'Test-First: not possible — stand-in'\n";

/// A round with a lead and a member that commits once, reports DONE, and reports DONE again when it is woken; the
/// checklist is on when `checklist` is set, and its publication waits `minutes` minutes for the report.
async fn checklist_rig(checklist: bool, minutes: u32) -> Rig {
    checklist_rig_with(checklist, minutes, "script:both,done:Fixed,sleep", ("sleep", "sleep")).await
}

/// The rig of [`checklist_rig`], with the member's scenario `member` and the two reviewers' scenarios `reviewers`.
async fn checklist_rig_with(
    checklist: bool,
    minutes: u32,
    member: &'static str,
    reviewers: (&'static str, &'static str),
) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", member),
            investigator("inv-r1", reviewers.0),
            investigator("inv-r2", reviewers.1),
        ],
        5,
        true,
    )
    .await;
    let key = if checklist {
        "worker_checklist = \"docs/review-checklist.md\"\n"
    } else {
        ""
    };
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let config = config.replace(
        "[tiers]\n",
        "[agents.glm-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\"]\n",
    );
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{config}publication = \"per-item\"\n[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\n\
{key}[workers]\nchecklist_minutes = {minutes}\n"
        ),
    )
    .unwrap();
    for (name, text) in [
        ("tests/existing.txt", "a\nb\nc\n"),
        ("src/code.txt", "code\n"),
        (
            "docs/review-checklist.md",
            "# Checklist before the review\n\n1. A config key has its docs.\n",
        ),
    ] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed checklist inputs"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);

    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("both.sh"),
        format!("set -eu\ncommit() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }}\n{BOTH}"),
    )
    .unwrap();
    rig
}

/// The scenario of a pool worker that reads the checklist and flags one line of the diff: the stand-in CLI ends its run
/// with this report and `STATUS: DONE`, as a worker does.
const REPORTING: &str = "done:FLAGS: 1 — 8. src/a.txt:1 the changed test file is not listed";

/// Gives the pool worker the stand-in CLI with `scenario`, so that the daemon runs it for the checklist request and settles
/// its report as it settles the report of any pool worker.
fn run_worker(rig: &Rig, scenario: &str) {
    let root = rig.home.root().display();
    let table = format!(
        "[agents.glm-1]\ncli = \"claude\"\nargs = [\"--scenario\", \"{scenario}\", \"--as\", \"glm-1\", \"--home\", \"{root}\", \
         \"--bus-bin\", \"{}\", \"--bus-dir\", \"{root}/bus\"]\n",
        crate::daemon::owner::fixture::agentbus_binary().display(),
    );
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let changed = config.replace("[agents.glm-1]\ncli = \"claude\"\n", &table);
    assert_ne!(changed, config, "the pool worker is in the configuration");
    std::fs::write(rig.home.config_file(), changed).unwrap();
}

/// Starts the rig with a history, so that the daemon's log events can be read back.
async fn start_logged(rig: &mut Rig) {
    let layer = HistoryLayer::deferred(LogLevel::Info, rig.history_test_clock(), Secrets::default());
    rig.start_with_log_layer(layer).await;
}

/// The bus of the rig's home, as the daemon runs it.
fn bus(rig: &Rig) -> AgentBus {
    AgentBus::new(
        Program::from_str(crate::daemon::owner::fixture::agentbus_binary().to_str().unwrap()).unwrap(),
        AbsolutePath::from_str(rig.home.root().to_str().unwrap()).unwrap(),
    )
}

/// The pool worker of the configuration.
fn worker() -> AgentName {
    "glm-1".parse().unwrap()
}

/// Waits for the next request the bus gives to the pool worker, as the worker would take it.
async fn checklist_request(rig: &Rig) -> DelegationRequest {
    let bus = bus(rig);
    tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(request) = bus.helper_next(&worker()).await.unwrap() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a checklist request for the pool worker")
}

/// Answers the request as the worker does when it ends: `status` and `summary`.
async fn answer(rig: &Rig, request: &DelegationRequest, status: DelegationStatus, summary: &str) {
    bus(rig)
        .helper_set(
            request.id,
            &DelegationUpdate {
                status: Some(status),
                task: None,
                summary: Some(summary.to_owned()),
            },
        )
        .await
        .unwrap();
}

/// The messages the bus holds, as its file keeps them; empty until the first message is written.
fn bus_messages(rig: &Rig) -> String {
    std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default()
}

/// Whether the daemon logged `event`, read back from the history.
fn logged(rig: &Rig, event: LogEvent) -> bool {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .iter()
        .any(|entry| entry.event() == event)
}

/// Wakes the task of `task` with the same command as `agent say`, so that it runs again.
async fn wake(rig: &Rig, task: &TaskId) {
    use agent_core::protocol::{Client, Command, Reply, SayRequest, SayText, Target};
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Say(SayRequest {
                target: Target::Task(task.clone()),
                text: SayText::try_from("Check the current item status.".to_owned()).unwrap(),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// Whether the bus holds no request for the pool worker: nothing is queued to be checked.
async fn no_checklist_request(rig: &Rig) -> bool {
    bus(rig).helper_next(&worker()).await.unwrap().is_none()
}

#[tokio::test]
async fn publication_waits_for_the_checklist_and_asks_once() {
    let mut rig = checklist_rig(true, 15).await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    let request = checklist_request(&rig).await;
    assert_eq!(request.request.lines().next(), Some(TITLE), "{}", request.request);
    rig.wait_for("the ask to be logged", || logged(&rig, LogEvent::ReviewChecklistAsked))
        .await;
    let state = rig.state();
    let phase = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team")
        .phase();
    assert!(
        !matches!(phase, ItemPhase::InReview { .. }),
        "the round waits for the checklist, it is not in review: {phase:?}"
    );

    wake(&rig, &tasks[1]).await;
    rig.prompt(&tasks[1], 2).await;
    rig.status_is(&tasks[1], agent_core::status::TaskStatus::Waiting).await;
    assert!(
        no_checklist_request(&rig).await,
        "a second look asks no second checklist"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_checklist_report_reaches_the_lead_and_the_round_goes_to_review() {
    let mut rig = checklist_rig(true, 15).await;
    run_worker(&rig, REPORTING);
    start_logged(&mut rig).await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    rig.wait_for("the report to be sent to the lead", || {
        bus_messages(&rig).contains("The worker's checklist before the review")
    })
    .await;
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    // The report woke the member that publishes the item: the round went to its review only after that run ended DONE.
    let runs = state.find_task(&tasks[1]).expect("the member").member.runs().len();
    assert!(
        runs >= 2,
        "the member ran again on the report before the review: {runs} runs"
    );
    let report = bus_messages(&rig);
    assert!(report.contains("the changed test file is not listed"), "{report}");
    assert!(no_checklist_request(&rig).await, "the checklist is asked once per pass");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_checklist_does_not_hold_the_round() {
    let mut rig = checklist_rig(true, 15).await;
    start_logged(&mut rig).await;
    rig.run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    let request = checklist_request(&rig).await;
    answer(
        &rig,
        &request,
        DelegationStatus::Failed,
        "Result: the worker ran out of turns.",
    )
    .await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.wait_for("the end of the checklist to be logged", || {
        logged(&rig, LogEvent::ReviewChecklistEnded)
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn the_round_goes_on_after_checklist_minutes() {
    let mut rig = checklist_rig(true, 1).await;
    start_logged(&mut rig).await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    let _request = checklist_request(&rig).await;
    rig.advance_history_days(1);
    wake(&rig, &tasks[1]).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.wait_for("the timeout to be logged", || {
        logged(&rig, LogEvent::ReviewChecklistEnded)
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn without_the_key_publication_is_unchanged() {
    let mut rig = checklist_rig(false, 15).await;
    start_logged(&mut rig).await;
    rig.run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    assert!(
        no_checklist_request(&rig).await,
        "no request goes to the bus without the key"
    );
    assert!(!logged(&rig, LogEvent::ReviewChecklistAsked));
    rig.stop().await.unwrap();
}

/// The first line of the request for the checklist of the fix pass of the round.
const FIX_TITLE: &str = "Checklist before the review of 1.1, fix pass 1";

/// The first reviewer asks for one change to the diff.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/a.txt:1 — the case is untested → add coverage\\n   CHECK: read src/a.txt:1\\nSUMMARY: changes";

/// The second reviewer approves the round, so the review pass closes with the first reviewer's finding.
const APPROVE_ONCE: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

#[tokio::test]
async fn a_fix_pass_gets_its_own_checklist() {
    let mut rig = checklist_rig_with(
        true,
        15,
        "script:both,done:Fixed,fix-work,done:Fixed,sleep",
        (CHANGES_ONCE, APPROVE_ONCE),
    )
    .await;
    run_worker(&rig, "done:NO FLAGS");
    start_logged(&mut rig).await;
    rig.run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    let bus = bus(&rig);
    let fix = tokio::time::timeout(PATIENCE, async {
        loop {
            let entries = bus.helper_list(true).await.unwrap();
            if let Some(entry) = entries
                .into_iter()
                .find(|entry| entry.request.lines().next() == Some(FIX_TITLE))
            {
                return entry;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a checklist request for the fix pass");
    let entries = bus.helper_list(true).await.unwrap();
    assert!(
        entries.iter().any(|entry| entry.request.lines().next() == Some(TITLE)),
        "the first pass had its own checklist request too"
    );
    assert_eq!(fix.request.lines().next(), Some(FIX_TITLE), "{}", fix.request);
    rig.stop().await.unwrap();
}

/// Runs the round of an asked checklist that the worker answers, and records the two checklist events it logs.
pub(in crate::daemon::owner) async fn record_review_checklist_events(
    observed: &mut std::collections::BTreeSet<LogEvent>,
) {
    let mut rig = checklist_rig(true, 15).await;
    start_logged(&mut rig).await;
    rig.run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;
    let request = checklist_request(&rig).await;
    answer(
        &rig,
        &request,
        DelegationStatus::Failed,
        "Result: the worker ran out of turns.",
    )
    .await;
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.wait_for("the checklist events to be logged", || {
        logged(&rig, LogEvent::ReviewChecklistAsked) && logged(&rig, LogEvent::ReviewChecklistEnded)
    })
    .await;
    rig.stop().await.unwrap();
    observed.insert(LogEvent::ReviewChecklistAsked);
    observed.insert(LogEvent::ReviewChecklistEnded);
}
