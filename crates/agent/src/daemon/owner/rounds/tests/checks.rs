//! The checks before a review in a daemon: a round that the checks hold back starts no review, the team is given the
//! reasons or the human is asked, and the answer starts the review or sends the round back — against a fake GitHub, a bare
//! `origin` and stand-ins for the model CLIs that do what a script says.

use std::num::NonZeroU32;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use agent_core::decide::checks::Subject;
use agent_core::decide::control::DecidedBy;
use agent_core::ids::TaskId;
use agent_core::protocol::{
    AnswerInput, AnswerList, AnswerRequest, Client, Command, FailureKind, Reply, ShowRequest, Target,
};
use agent_core::questions::{QuestionsFile, Verdict};
use agent_core::state::{ChecksRecord, ItemPhase, MergeMode, PhaseKind};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::Writer;
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::store::load_checks_record;
use agent_runtime::team_prompts::TeamPrompts;
use rand::{SeedableRng, rngs::StdRng};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use super::fake_github::SLUG;
use super::rig::{ONE, Rig, git, investigator, normal, open_store};
use crate::daemon::owner::{MAX_RUNS, Owner, OwnerParts, Pulls};

/// Reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// A reviewer that approves.
const APPROVE: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer that asks for changes the first time and approves afterwards.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// What every script starts with: git commits as a stand-in without signing. A script adds the files it changed by name:
/// the stand-in CLI leaves files of its own (`.fake-*`) in the worktree, which a commit must not carry to the reviewers.
const PRELUDE: &str = "set -eu\ncommit() { git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }\n";

/// A rig with `lead` as the solo agent and two investigators with the scenarios `first` and `second`; the repository of
/// the team has the checks table, `check_passes` of them, and a test, a protected file and a file of code in its history.
async fn checking_rig(lead: &'static str, check_passes: u32, first: &'static str, second: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", lead),
            investigator("inv-r1", first),
            investigator("inv-r2", second),
        ],
        5,
        false,
    )
    .await;
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = text.replace(
        "fix_passes = 5",
        &format!("fix_passes = 5\ncheck_passes = {check_passes}"),
    );
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{text}[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"
        ),
    )
    .unwrap();
    for (name, text) in [
        ("tests/existing.txt", "a\nb\nc\n"),
        ("src/code.txt", "code\n"),
        ("ci/gate.sh", "true\n"),
    ] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(
        &rig.repo,
        &["commit", "-q", "-m", "Seed the tests, the code and the gate"],
    );
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig
}

/// Writes the script `name` of the stand-in CLI: `body` after the prelude.
fn script(rig: &Rig, name: &str, body: &str) {
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.sh")), format!("{PRELUDE}{body}")).unwrap();
}

/// The scripts most tests use.
fn scripts(rig: &Rig) {
    script(
        rig,
        "edit-test",
        "sed -i 2d tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Change the existing test'\n",
    );
    script(
        rig,
        "restore-test",
        "git checkout main -- tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Restore the test'\n",
    );
    script(
        rig,
        "code-only",
        "echo 'fn a() {}' > src/a.txt\ngit add src/a.txt\ncommit -m 'Add code'\n",
    );
    script(
        rig,
        "add-test",
        "echo case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'Add a test' -m 'Test-First: not possible — stand-in'\n",
    );
    script(
        rig,
        "code-and-test",
        "echo case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: Add a test'\necho 'fn a() {}' > src/a.txt\ngit add src/a.txt\ncommit -m 'Add code'\n",
    );
    script(
        rig,
        "protected",
        "echo 'exit 0' >> ci/gate.sh\ngit add ci/gate.sh\ncommit -m 'Change the gate'\n",
    );
}

/// Answers questions number `number` of `task` with the verdict `text`.
async fn answer(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text(text).unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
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
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// Replaces the description of pull request `number` on the fake GitHub, as the human or the team does on GitHub.
async fn edit_description(rig: &Rig, number: u32, body: &str) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let url = rig.github.url();
    let address = url.strip_prefix("http://").unwrap();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let payload = serde_json::json!({ "body": body }).to_string();
    let request = format!(
        "PATCH /repos/{SLUG}/pulls/{number} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

/// The record of the checks of `task`.
async fn record(rig: &Rig, task: &TaskId) -> ChecksRecord {
    load_checks_record(&rig.home, task).await.unwrap().unwrap_or_default()
}

/// Holds the channel consumers of a stepped owner, so that the owner's sends do not fail.
struct Stepped {
    /// The production owner, driven method by method: no scheduling loop runs.
    owner: Owner,
    /// The history writer to close before the test ends.
    writer: Option<Writer>,
    /// Notices are retained for the whole test.
    _notices: mpsc::Receiver<crate::daemon::notifier::Delivery>,
    /// Events are retained for the whole test.
    _events: broadcast::Receiver<agent_core::protocol::Event>,
}

/// Opens a production owner over the stopped rig's home, without its scheduling loop.
async fn stepped(rig: &Rig) -> Stepped {
    let store = open_store(rig).await;
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let texts = Arc::new(HarnessPrompts::load(&prompts, language).await.unwrap());
    let opened = crate::daemon::history::open(&settings, &rig.home).await;
    let engine = RunEngine::new(EngineParts {
        store: Arc::clone(&store),
        texts: Arc::clone(&texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: rig.history_test_clock(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: std::time::Duration::from_millis(20),
            hang: std::time::Duration::from_secs(20),
            stop_grace: std::time::Duration::from_secs(5),
        },
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
    })
    .with_history(opened.history.clone());
    let (notices, deliveries) = mpsc::channel(64);
    let (events, kept) = broadcast::channel(64);
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let parts = OwnerParts {
        state: store.load().await.unwrap(),
        team_texts: Arc::new(TeamPrompts::load(&prompts, language).await.unwrap()),
        question_texts: Arc::new(QuestionsPrompts::load(&prompts, language).await.unwrap()),
        rules: Arc::new(PromptLoader::load(&prompts, language).await.unwrap()),
        bus: AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            rig.home.absolute_root().clone(),
        ),
        opens: None,
        engine,
        clock: rig.history_test_clock(),
        rng: StdRng::seed_from_u64(88),
        notices,
        events,
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        tick: std::time::Duration::from_millis(25),
        store,
        notifier: agent_runtime::notify::Notifier::from_config(
            settings.config.notifications(),
            &rig.home,
            &settings.secrets,
        ),
        free_space: agent_runtime::disk::SharedFreeSpace::new(rig.free_space.clone()),
        settings,
        texts,
    };
    Stepped {
        owner: Owner::new(parts, CancellationToken::new())
            .with_history(opened.history)
            .with_pulls(pulls),
        writer: opened.writer,
        _notices: deliveries,
        _events: kept,
    }
}

/// The answer `allow` to question 1 of `task`.
fn allow_answer(task: &TaskId) -> AnswerRequest {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("allow").unwrap().unwrap(),
    }])
    .unwrap();
    AnswerRequest {
        task: task.clone(),
        number: NonZeroU32::MIN,
        answers,
    }
}

/// The phase of item `1.1` of the only team.
fn phase(rig: &Rig) -> ItemPhase {
    rig.state().teams()[0]
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
        .clone()
}

/// Waits until item `1.1` has its two reviews asked.
async fn reviews_asked(rig: &Rig) {
    rig.item_where(
        "1.1",
        "asked for reviews",
        |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
    )
    .await;
}

/// The questions file number `number` of `task`, read.
fn questions_of(rig: &Rig, task: &TaskId, number: u32) -> QuestionsFile {
    let path = rig.home.questions_file(task, NonZeroU32::new(number).unwrap());
    QuestionsFile::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

// ---- what only the human may allow ------------------------------------------------------------------------------------

#[tokio::test]
async fn a_round_that_edits_an_existing_test_asks_the_human_by_name_and_starts_no_review_until_they_allow_it() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;

    // Held: the pull request is a draft, no review is asked, the item is where the team left it.
    assert_eq!(phase(&rig).kind(), PhaseKind::InProgress);
    assert_eq!(rig.state().team(&team).unwrap().reviewers(), []);
    assert!(rig.github.pulls()[0].draft);
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
    // The question names the file and gives the human the words to answer with.
    let file = questions_of(&rig, &tasks[0], 1);
    assert_eq!(file.entries().len(), 1);
    assert!(
        file.entries()[0].title().contains("`tests/existing.txt`"),
        "{}",
        file.entries()[0].title()
    );
    assert!(
        file.entries()[0].body().contains("`allow`"),
        "{}",
        file.entries()[0].body()
    );
    assert!(file.entries()[0].recommendation().is_some());

    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    // The review started: the pull request is ready, and the allowance is recorded for the item.
    assert!(!rig.github.pulls()[0].draft);
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 1);
    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(
        kept.allowed_of(&["1.1".parse().unwrap()]),
        [Subject::Path("tests/existing.txt".parse().unwrap())]
    );
    assert_eq!(kept.asked, None);
    assert_eq!(rig.runs(&tasks[0]), 3);
    // The lead that put the question was told to do nothing else, and told what the answer was for afterwards.
    assert!(rig.prompt(&tasks[0], 2).await.contains("STATUS: QUESTIONS"));
    assert!(
        rig.prompt(&tasks[0], 3)
            .await
            .contains("THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS")
    );
}

#[tokio::test]
async fn what_the_human_refuses_goes_back_to_the_team_with_the_refusal_and_is_reviewed_once_it_is_undone() {
    let mut rig = checking_rig("script:edit-test,questions,done,script:restore-test", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "refuse").await;
    reviews_asked(&rig).await;
    let fix = rig.prompt(&tasks[0], 4).await;
    rig.stop().await.unwrap();

    assert!(fix.contains("THE ROUND IS NOT READY FOR ITS REVIEW"), "{fix}");
    assert!(fix.contains("check 1"), "{fix}");
    assert!(fix.contains("refused to allow"), "{fix}");
    assert!(fix.contains("`tests/existing.txt`"), "{fix}");
    // Nothing was allowed: the test was put back.
    assert_eq!(record(&rig, &tasks[0]).await.allowed_of(&["1.1".parse().unwrap()]), []);
}

#[tokio::test]
async fn a_round_that_changes_a_protected_file_waits_for_the_human() {
    let mut rig = checking_rig("script:protected,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let file = questions_of(&rig, &tasks[0], 1);
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        file.entries()[0].title().contains("`ci/gate.sh`"),
        "{}",
        file.entries()[0].title()
    );
    assert!(
        file.entries()[0].body().contains("judges a round"),
        "{}",
        file.entries()[0].body()
    );
}

#[tokio::test]
async fn a_checks_answer_with_a_non_human_authority_records_the_decider_in_allowed_by() {
    let mut rig = checking_rig("script:protected,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();

    let mut stepped = stepped(&rig).await;
    let decider = DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    };
    let reply = stepped
        .owner
        .answer_request(&Client::Cli, allow_answer(&tasks[0]), decider)
        .await
        .unwrap();
    assert!(
        matches!(&reply, Err(failure) if failure.kind == FailureKind::Refused),
        "{reply:?}"
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    let kept = record(&rig, &tasks[0]).await;

    assert!(
        kept.items
            .get(&"1.1".parse().unwrap())
            .is_none_or(|held| held.allowed_by.is_empty())
    );
}

/// A per-item team with checks, an asleep coordinator and a member that changes the gate and adds code without a test.
async fn per_item_checking_rig() -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", SILENT),
            normal("claude-1", "script:protected-and-code,questions,done,hold"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{config}publication = \"per-item\"\n[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"
        ),
    )
    .unwrap();
    for (name, text) in [
        ("tests/existing.txt", "a\nb\nc\n"),
        ("src/code.txt", "code\n"),
        ("ci/gate.sh", "true\n"),
    ] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(
        &rig.repo,
        &["commit", "-q", "-m", "Seed the tests, the code and the gate"],
    );
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "protected-and-code",
        "echo 'exit 0' >> ci/gate.sh\necho 'fn a() {}' > src/a.txt\ngit add ci/gate.sh src/a.txt\ncommit -m 'Change the gate and add code'\n",
    );
    rig
}

#[tokio::test]
async fn a_per_item_round_status_before_the_pr_reads_the_holders_checks_record() {
    let mut rig = per_item_checking_rig().await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;
    let holder = tasks[1].clone();
    rig.status_is(&holder, TaskStatus::Questions).await;
    let round = rig.state().team(&team).unwrap().rounds().last().unwrap().id().clone();
    rig.stop().await.unwrap();

    let mut stepped = stepped(&rig).await;
    let decider = DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    };
    let reply = stepped
        .owner
        .answer_request(&Client::Cli, allow_answer(&holder), decider)
        .await
        .unwrap();
    assert!(
        matches!(&reply, Err(failure) if failure.kind == FailureKind::Refused),
        "{reply:?}"
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    rig.start().await;
    let item: agent_core::ids::ItemId = "1.1".parse().unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Show(ShowRequest {
                target: Target::Round(round),
            }),
        )
        .await
        .unwrap();
    let detail = match reply {
        Reply::Round { round } => *round,
        other => panic!("expected the detail of the round: {other:?}"),
    };
    let kept = record(&rig, &holder).await;
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(detail.pr.is_none(), "the pull request is not recorded yet");
    assert_eq!(detail.allowed_by, Vec::new());
    assert!(kept.items.get(&item).is_none_or(|held| held.allowed_by.is_empty()));
    assert!(matches!(
        state.teams()[0].item(item).unwrap().phase(),
        ItemPhase::InProgress { .. }
    ));
}

// ---- what the team can fix ------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_round_that_changes_code_without_a_test_goes_back_to_the_team_with_the_reason_and_starts_no_review() {
    let mut rig = checking_rig("script:code-only,script:add-test", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("THE ROUND IS NOT READY FOR ITS REVIEW (pull request #1, check 1)"),
        "{back}"
    );
    assert!(back.contains("Test-First: not possible"), "{back}");
    assert!(back.contains("agent gate"), "{back}");
    // The human was not asked, and the review waited for the fixed head: one pull request, made ready once.
    assert_eq!(
        rig.state().team(&team).unwrap().find(&tasks[0]).unwrap().1.questions(),
        []
    );
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 1);
    assert_eq!(record(&rig, &tasks[0]).await.passes_of(&["1.1".parse().unwrap()]), 1);
}

#[tokio::test]
async fn a_round_whose_code_was_committed_before_its_red_commit_goes_back_to_the_team_naming_the_commit() {
    let mut rig = checking_rig("script:code-then-red,done", 5, SILENT, SILENT).await;
    script(
        &rig,
        "code-then-red",
        "echo 'fn a() {}' > src/a.txt\ngit add src/a.txt\ncommit -m 'Add the code'\necho case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'Add the test of the function'\n",
    );
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    let code: String = git(
        &rig.worktree(&tasks[0]),
        &["log", "-1", "--format=%H", "--grep=^Add the code"],
    )
    .chars()
    .take(7)
    .collect();
    rig.stop().await.unwrap();

    assert!(
        back.contains("THE ROUND IS NOT READY FOR ITS REVIEW (pull request #1, check 1)"),
        "{back}"
    );
    assert!(
        back.contains(&format!("Commit {code} changes production code")),
        "{back}"
    );
    assert!(back.contains("`RED:`"), "{back}");
    assert!(back.contains("Test-First: not possible"), "{back}");
    // The team can fix it: the human was not asked and no review started.
    assert_eq!(
        rig.state().team(&team).unwrap().find(&tasks[0]).unwrap().1.questions(),
        []
    );
    assert_eq!(rig.state().team(&team).unwrap().reviewers(), []);
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}

#[tokio::test]
async fn a_round_whose_pushed_code_has_a_red_commit_with_its_test_after_it_goes_on_to_review() {
    let mut rig = checking_rig("script:code-then-red,done", 5, SILENT, SILENT).await;
    script(
        &rig,
        "code-then-red",
        "echo 'fn a() {}' > src/a.txt\ngit add src/a.txt\ncommit -m 'Add the code'\necho case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: its test'\n",
    );
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    // The round is not sent back: the human was not asked, and no check pass was counted against the lead.
    assert_eq!(
        rig.state().team(&team).unwrap().find(&tasks[0]).unwrap().1.questions(),
        []
    );
    assert_eq!(record(&rig, &tasks[0]).await.passes_of(&["1.1".parse().unwrap()]), 0);
}

#[tokio::test]
async fn after_its_passes_the_human_is_asked_and_their_answer_starts_the_review() {
    let mut rig = checking_rig("script:code-only,done,questions,done", 1, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let file = questions_of(&rig, &tasks[0], 1);
    // The team was sent back once and did nothing about it.
    assert!(rig.prompt(&tasks[0], 2).await.contains("check 1"));
    assert_eq!(phase(&rig).kind(), PhaseKind::InProgress);
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        file.entries()[0].title().contains("production code"),
        "{}",
        file.entries()[0].title()
    );
    assert!(
        file.entries()[0].body().contains("1 time(s)"),
        "{}",
        file.entries()[0].body()
    );
    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), [Subject::NoTests]);
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
}

// ---- a test that was frozen -------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_green_commit_that_edits_the_test_of_its_red_commit_goes_to_the_human_with_the_commit_and_the_file() {
    let mut rig = checking_rig("script:red-green,done", 2, SILENT, SILENT).await;
    script(
        &rig,
        "red-green",
        "printf 'x\\ny\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: a test'\necho 'fn a() {}' > src/a.txt\nsed -i 1d tests/new.txt\ngit add src/a.txt tests/new.txt\ncommit -m 'GREEN: code a'\n",
    );
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    // The team cannot repair a commit that is in its branch: the human is asked at once, and the question names it.
    rig.wait_for("the question of the checks", || {
        rig.home.questions_file(&tasks[0], NonZeroU32::MIN).exists()
    })
    .await;
    let back = questions_of(&rig, &tasks[0], 1).entries()[0].body().to_owned();
    let told = rig.prompt(&tasks[0], 2).await;
    // A commit is named by its first seven digits.
    let short = |grep: &str| -> String {
        git(&rig.worktree(&tasks[0]), &["log", "-1", "--format=%H", grep])
            .chars()
            .take(7)
            .collect()
    };
    let (green, red) = (short("--grep=^GREEN"), short("--grep=^RED"));
    rig.stop().await.unwrap();

    assert!(back.contains("`tests/new.txt`"), "{back}");
    assert!(back.contains(&green), "{back}");
    assert!(back.contains(&red), "{back}");
    assert!(back.contains("TEST-FIX:"), "{back}");
    assert!(!told.contains("THE ROUND IS NOT READY"), "{told}");
    assert_eq!(rig.state().team(&team).unwrap().reviewers(), []);
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}

// Rule: a `TEST-FIX:` commit needs nothing from the team but itself: the harness lists it in the description of the
// pull request, so the round goes to its review at the first check.
#[tokio::test]
async fn the_same_change_as_a_test_fix_goes_to_review_and_the_harness_lists_it_in_the_description() {
    let mut rig = checking_rig("script:red-testfix,slowdone", 5, SILENT, SILENT).await;
    script(
        &rig,
        "red-testfix",
        "printf 'x\\ny\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: a test'\nprintf 'x\\nz\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'TEST-FIX: the second line was wrong'\necho 'fn a() {}' > src/a.txt\ngit add src/a.txt\ncommit -m 'GREEN: code a'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    let fix = git(
        &rig.worktree(&tasks[0]),
        &["log", "-1", "--format=%H", "--grep=^TEST-FIX"],
    );
    rig.stop().await.unwrap();

    let pull = &rig.github.pulls()[0];
    assert!(!pull.draft);
    assert!(
        pull.body.contains(&format!(
            "## Tests changed after RED\n\nThe harness lists here every commit of the branch whose subject starts with \
             `TEST-FIX:`, with what its message says.\n\n- [`{fix}`](https://github.com/octo/example/commit/{fix}) — TEST-FIX: the second line was wrong\n"
        )),
        "{}",
        pull.body
    );
    // Nobody was sent back: the first check let the round through.
    assert_eq!(rig.runs(&tasks[0]), 1);
    assert_eq!(record(&rig, &tasks[0]).await.passes_of(&["1.1".parse().unwrap()]), 0);
}

// ---- after a fix pass -------------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_checks_run_again_on_the_head_of_a_fix_pass_and_a_head_they_hold_back_is_not_pushed() {
    let mut rig = checking_rig(
        "script:code-and-test,fix-script:edit-test,questions",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    // The first review pass is clean and is reviewed; the fix pass then edits an existing test.
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    let file = questions_of(&rig, &tasks[0], 1);
    rig.stop().await.unwrap();

    assert!(
        file.entries()[0].title().contains("`tests/existing.txt`"),
        "{}",
        file.entries()[0].title()
    );
    assert!(matches!(phase(&rig), ItemPhase::Fixing { .. }));
    // The held head stayed on the worktree's branch: the remote still has the head that was reviewed.
    assert_ne!(rig.remote_tip(&branch), git(&rig.repo, &["rev-parse", &branch]));
    assert_eq!(rig.github.comments(1).len(), 1);
    assert!(rig.github.comments(1)[0].starts_with("<!-- agent-findings -->"));
}

// ---- no table ---------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_repository_without_the_checks_table_goes_straight_to_review_whatever_the_round_does() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:edit-test"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    std::fs::create_dir_all(rig.repo.join("tests")).unwrap();
    std::fs::write(rig.repo.join("tests/existing.txt"), "a\nb\nc\n").unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed a test"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
    assert!(!rig.home.checks_file(&tasks[0]).exists());
    assert_eq!(rig.runs(&tasks[0]), 1);
}

// ---- the question and its messenger ---------------------------------------------------------------------------------

/// Waits until the daemon has looked at its teams since now: its answer to a request comes between two turns of its loop,
/// and each turn starts with a look at the teams that something happened to.
async fn looked_again(rig: &Rig) {
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(
                Client::Cli,
                Command::Status(agent_core::protocol::StatusRequest { target: None }),
            )
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

#[tokio::test]
async fn a_lead_that_does_not_put_the_question_has_it_put_to_the_human_when_its_run_ends() {
    // The lead edits a test and then ends its turn with `done` when woken to put the checks question.
    let mut rig = checking_rig("script:edit-test,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.notification_with("questions-1.md").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 2);
    let state = rig.state();
    let questions = state.team(&team).unwrap().find(&tasks[0]).unwrap().1.questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].number(), NonZeroU32::MIN);
    assert!(questions[0].is_open());
    assert_eq!(record(&rig, &tasks[0]).await.asked.map(|asked| asked.relays), Some(0));
    assert!(
        rig.notifications()
            .iter()
            .all(|text| !text.contains("no question was put to you")),
        "{:?}",
        rig.notifications()
    );
    assert_eq!(phase(&rig).kind(), PhaseKind::InProgress);
}

#[tokio::test]
async fn while_the_human_has_not_answered_nothing_is_asked_again_and_the_lead_is_not_woken() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    looked_again(&rig).await;
    let questions = std::fs::read_to_string(rig.home.questions_file(&tasks[0], NonZeroU32::MIN)).unwrap();
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 2);
    assert_eq!(
        std::fs::read_to_string(rig.home.questions_file(&tasks[0], NonZeroU32::MIN)).unwrap(),
        questions
    );
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
}

#[tokio::test]
async fn the_answer_of_the_human_is_kept_across_a_restart_of_the_daemon() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
    assert_eq!(
        record(&rig, &tasks[0]).await.allowed_of(&["1.1".parse().unwrap()]),
        [Subject::Path("tests/existing.txt".parse().unwrap())]
    );
}

#[tokio::test]
async fn each_question_is_answered_for_its_own_file_and_only_what_was_refused_goes_back_to_the_team() {
    let mut rig = checking_rig("script:edit-two,questions,done,script:restore-other", 2, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "edit-two",
        "sed -i 2d tests/existing.txt\nsed -i 2d tests/other.txt\ngit add tests/existing.txt tests/other.txt\ncommit -m 'Change two tests'\n",
    );
    script(
        &rig,
        "restore-other",
        "git checkout main -- tests/other.txt\ngit add tests/other.txt\ncommit -m 'Restore the other test'\n",
    );
    std::fs::write(rig.repo.join("tests/other.txt"), "x\ny\nz\n").unwrap();
    git(&rig.repo, &["add", "tests/other.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed another test"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let file = questions_of(&rig, &tasks[0], 1);
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("allow except tests/other.txt").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    reviews_asked(&rig).await;
    let back = rig.prompt(&tasks[0], 4).await;
    rig.stop().await.unwrap();

    assert_eq!(file.entries().len(), 1);
    let body = file.entries()[0].body();
    assert!(
        body.contains("`tests/existing.txt`") && body.contains("`tests/other.txt`"),
        "{body}"
    );
    assert!(
        back.contains("refused to allow") && back.contains("- `tests/other.txt`"),
        "{back}"
    );
    assert!(!back.contains("tests/existing.txt"), "{back}");
    assert_eq!(
        record(&rig, &tasks[0]).await.allowed_of(&["1.1".parse().unwrap()]),
        [Subject::Path("tests/existing.txt".parse().unwrap())]
    );
}

// ---- what the description names ---------------------------------------------------------------------------------------

/// A list whose item names the file the scripts put a lint suppression in.
const NAMES_A_FILE: &str = "\
Build the thing.

1. First
[ ] 1.1 The first item
    Add a function to src/lib.rs.
    Expected result:
    - the function works
";

#[tokio::test]
async fn a_file_that_only_the_text_of_the_item_names_is_not_disclosed_to_the_checks() {
    let mut rig = checking_rig("script:allow-lint,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "allow-lint",
        "printf '#[allow(dead_code)]\\nfn a() {}\\n' > src/lib.rs\necho case > tests/new.txt\ngit add src/lib.rs tests/new.txt\ncommit -m 'Add a function and its test'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], NAMES_A_FILE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("`src/lib.rs`") && back.contains("suppress a lint"),
        "{back}"
    );
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}

#[tokio::test]
async fn a_file_that_somebody_names_in_the_description_after_the_check_is_disclosed() {
    let mut rig = checking_rig("script:allow-lint,slowdone", 5, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "allow-lint",
        "echo case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: Add a test'\nprintf '#[allow(dead_code)]\\nfn a() {}\\n' > src/lib.rs\ngit add src/lib.rs\ncommit -m 'Add a function'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], NAMES_A_FILE, MergeMode::Autopilot, None).await;
    rig.wait_for("the pull request", || !rig.github.pulls().is_empty())
        .await;
    let described = rig.github.pulls()[0].body.clone();
    edit_description(&rig, 1, &format!("{described}\n\n## Suppressions\n\n- `src/lib.rs`: the allow stays until the next item wires the function.\n")).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
    assert_eq!(record(&rig, &tasks[0]).await.passes_of(&["1.1".parse().unwrap()]), 1);
}

// ---- an attribute the round only edits -----------------------------------------------------------------------------

#[tokio::test]
async fn a_round_that_edits_one_line_of_a_wrapped_attribute_to_a_suppression_goes_back_to_the_team() {
    let mut rig = checking_rig("script:edit-attribute,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    std::fs::write(
        rig.repo.join("src/wired.rs"),
        "#[cfg_attr(\n    not(test),\n    derive(Debug),\n)]\nstruct Wired;\n",
    )
    .unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Add a wrapped attribute"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "edit-attribute",
        "printf '#[cfg_attr(\\n    not(test),\\n    expect(dead_code, reason = \"later\"),\\n)]\\nstruct Wired;\\n' > src/wired.rs\necho case > tests/new.txt\ngit add src/wired.rs tests/new.txt\ncommit -m 'Edit the attribute and add its test'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("`src/wired.rs`") && back.contains("suppress a lint"),
        "{back}"
    );
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}

#[tokio::test]
async fn a_round_that_edits_a_line_far_below_the_opener_of_its_attribute_goes_back_to_the_team() {
    let mut rig = checking_rig("script:edit-attribute,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    let attribute = |applied: &str| {
        let fillers = (0..14)
            .map(|n| format!("    cfg_attr_filler_{n}(true),"))
            .collect::<Vec<_>>()
            .join("\\n");
        format!("#[cfg_attr(\\n    not(test),\\n{fillers}\\n    {applied},\\n)]\\nstruct Wired;\\n")
    };
    std::fs::write(
        rig.repo.join("src/wired.rs"),
        attribute("derive(Debug)").replace("\\n", "\n"),
    )
    .unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Add a long wrapped attribute"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "edit-attribute",
        &format!(
            "printf '{}' > src/wired.rs\necho case > tests/new.txt\ngit add src/wired.rs tests/new.txt\ncommit -m 'Edit the attribute and add its test'\n",
            attribute("allow(dead_code)")
        ),
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("`src/wired.rs`") && back.contains("suppress a lint"),
        "{back}"
    );
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}

// ---- what the history records of the checks -----------------------------------------------------------------------------

/// The `Checked` events of `team`, in the order they were written.
fn checked(rig: &Rig, team: &agent_core::ids::TeamId) -> Vec<agent_core::history::HistoryEvent> {
    agent_runtime::history::Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(team)
        .unwrap()
        .into_iter()
        .filter_map(|stored| match stored.record {
            agent_core::history::Record::Event(event) => Some(event.event),
            _ => None,
        })
        .filter(|event| event.kind() == agent_core::history::EventKind::Checked)
        .collect()
}

#[tokio::test]
async fn the_checks_are_recorded_with_each_issue_and_what_followed_sent_back_asked_of_the_human_and_allowed() {
    use agent_core::decide::round::AskReason;
    use agent_core::history::{CheckOutcome, HistoryEvent};

    let mut rig = checking_rig("script:code-only,done,questions,done", 1, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let events = checked(&rig, &team);
    let outcomes: Vec<CheckOutcome> = events
        .iter()
        .map(|event| match event {
            HistoryEvent::Checked { outcome, .. } => *outcome,
            other => panic!("not a check: {other:?}"),
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            CheckOutcome::SentBack {
                pass: NonZeroU32::MIN,
                of: 1
            },
            CheckOutcome::AskedHuman {
                reason: AskReason::PassesUsed,
                question: NonZeroU32::MIN
            },
            CheckOutcome::Allowed,
        ]
    );
    let HistoryEvent::Checked { pr, head, issues, .. } = &events[0] else {
        panic!("not a check")
    };
    assert_eq!(pr.map(|pr| pr.get().get()), Some(1));
    assert_eq!(head.as_str(), rig.remote_tip(&rig.github.pulls()[0].head));
    assert_eq!(issues.len(), 1);
    assert!(issues[0].contains("production code"), "{}", issues[0]);
    let HistoryEvent::Checked { issues: allowed, .. } = &events[2] else {
        panic!("not a check")
    };
    assert_eq!(allowed.len(), 1);
    assert!(allowed[0].contains("production code"), "{}", allowed[0]);
}

#[tokio::test]
async fn what_the_human_refuses_is_recorded_as_a_round_sent_back_with_the_refused_issue() {
    use agent_core::history::{CheckOutcome, HistoryEvent};

    let mut rig = checking_rig("script:edit-test,questions,done,script:restore-test", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "refuse").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let events = checked(&rig, &team);
    assert_ne!(events.len(), 0, "no check was recorded");
    let HistoryEvent::Checked { issues, outcome, .. } = &events[events.len() - 1] else {
        panic!("not a check")
    };
    assert!(matches!(outcome, CheckOutcome::SentBack { .. }), "{outcome:?}");
    assert!(
        issues.iter().any(|issue| issue.contains("tests/existing.txt")),
        "{issues:?}"
    );
}

#[tokio::test]
async fn a_head_pushed_to_an_existing_draft_after_the_checks_sent_it_back_is_recorded_as_a_push() {
    use agent_core::history::{HistoryEvent, Record};

    let mut rig = checking_rig("script:code-only,script:add-test", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let events: Vec<HistoryEvent> = agent_runtime::history::Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap()
        .into_iter()
        .filter_map(|stored| match stored.record {
            Record::Event(event) => Some(event.event),
            _ => None,
        })
        .collect();
    let opened_head = events
        .iter()
        .find_map(|event| match event {
            HistoryEvent::PullOpened { head, .. } => Some(head.clone()),
            _ => None,
        })
        .expect("no PullOpened");
    let reviewed_head = events
        .iter()
        .find_map(|event| match event {
            HistoryEvent::ReviewAsked { head, .. } => Some(head.clone()),
            _ => None,
        })
        .expect("no ReviewAsked");
    assert_ne!(opened_head, reviewed_head);
    let pushed_heads: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            HistoryEvent::PullPushed { pr, head } => Some((pr.get().get(), head.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(pushed_heads, [(1, reviewed_head)], "{events:?}");
}

// ---- the story of a round the checks held back --------------------------------------------------------------------------

#[tokio::test]
async fn a_round_the_checks_send_back_once_and_then_ask_the_human_about_is_told_with_both_and_the_allowance() {
    use super::history_stories_tests::{Normalized, check_story, golden};

    let mut rig = checking_rig("script:code-only,done,questions,done", 1, SILENT, SILENT).await;
    scripts(&rig);
    rig.start_with_rng(rand::SeedableRng::seed_from_u64(7)).await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.state_where("both reviewers to have run", |state| {
        let reviewers = state.team(&team).unwrap().reviewers();
        reviewers.len() == 2
            && reviewers.iter().all(|member| {
                !member.runs().is_empty()
                    && member
                        .runs()
                        .iter()
                        .all(|run| matches!(run.state(), agent_core::state::RunState::Ended { .. }))
            })
    })
    .await;
    rig.stop().await.unwrap();

    let (text, json) = check_story(&rig, &team);

    let sent_back = text.find("→ sent back to the team (pass 1 of 1)").expect(&text);
    let asked = text.find("→ the human is asked in questions 1").expect(&text);
    let allowed = text.find("→ allowed by the human: the reviews go on").expect(&text);
    let reviews = text.find("review pass 1 of #1 asked of").expect(&text);
    assert!(sent_back < asked && asked < allowed && allowed < reviews, "{text}");
    golden("story-checks.txt", &Normalized::of(&rig, &text, &json));
}

#[tokio::test]
async fn a_mixed_allow_and_refuse_answer_records_the_issues_the_human_allowed() {
    use agent_core::history::{CheckOutcome, HistoryEvent, Record};
    use agent_runtime::history::Reader;

    let mut rig = checking_rig("script:edit-two,questions,done,script:restore-other", 2, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "edit-two",
        "sed -i 2d tests/existing.txt\nsed -i 2d tests/other.txt\ngit add tests/existing.txt tests/other.txt\ncommit -m 'Change two tests'\n",
    );
    script(
        &rig,
        "restore-other",
        "git checkout main -- tests/other.txt\ngit add tests/other.txt\ncommit -m 'Restore the other test'\n",
    );
    std::fs::write(rig.repo.join("tests/other.txt"), "x\ny\nz\n").unwrap();
    git(&rig.repo, &["add", "tests/other.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed another test"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("allow except tests/other.txt").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    let allowed_issues: Vec<Vec<String>> = records
        .iter()
        .filter_map(|stored| match &stored.record {
            Record::Event(event) => match &event.event {
                HistoryEvent::Checked {
                    issues,
                    outcome: CheckOutcome::Allowed,
                    ..
                } => Some(issues.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(allowed_issues, [vec!["`tests/existing.txt`".to_owned()]]);
}

#[tokio::test]
async fn a_lint_suppression_named_in_the_lead_contribution_is_disclosed_before_review() {
    let mut rig = checking_rig("script:description-lint,done", 2, SILENT, SILENT).await;
    script(
        &rig,
        "description-lint",
        &format!(
            "echo case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: Add a test'\nprintf '#[allow(dead_code)]\\nfn a() {{}}\\n' > src/lib.rs\ngit add src/lib.rs\ncommit -m 'Add a function'\nprintf '## Suppressions\\n\\n- src/lib.rs: the function is wired by a later item.\\n' > '{}/tasks/'\"$(basename \"$PWD\")\"'/description.md'\n",
            rig.home.root().display()
        ),
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], NAMES_A_FILE, MergeMode::Autopilot, None).await;
    rig.wait_for("the checks to decide", || {
        !rig.github.calls("POST", "/graphql").is_empty() || rig.runs(&tasks[0]) > 1
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 1);
    assert_eq!(record(&rig, &tasks[0]).await.passes_of(&["1.1".parse().unwrap()]), 0);
}

#[tokio::test]
async fn grouped_allowances_cover_the_version_and_five_tests_and_reach_review() {
    let mut rig = checking_rig("script:edit-five-and-version,questions,done", 2, SILENT, SILENT).await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap().replace(
        "protected_paths = [\"ci/\"]",
        "protected_paths = [\"ci/\", \"Cargo.toml\"]",
    );
    std::fs::write(rig.home.config_file(), config).unwrap();
    std::fs::write(rig.repo.join("Cargo.toml"), "version = \"0.13.0\"\n").unwrap();
    for name in ["one", "two", "three", "four", "five"] {
        std::fs::write(rig.repo.join(format!("tests/{name}.txt")), "a\nb\nc\n").unwrap();
    }
    git(&rig.repo, &["add", "Cargo.toml", "tests"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the version and five tests"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "edit-five-and-version",
        "sed -i s/0.13.0/0.14.0/ Cargo.toml\nfor name in one two three four five; do sed -i 2d tests/$name.txt; done\ngit add Cargo.toml tests\ncommit -m 'Change the version and five tests'\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let file = questions_of(&rig, &tasks[0], 1);
    assert_eq!(file.entries().len(), 2);
    assert!(!file.instructions().contains("`ok`"));
    let answers = AnswerList::try_from(
        file.entries()
            .iter()
            .map(|entry| AnswerInput {
                question: entry.number(),
                verdict: Verdict::from_text("allow").unwrap().unwrap(),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;
    assert_eq!(
        record(&rig, &tasks[0])
            .await
            .allowed_of(&["1.1".parse().unwrap()])
            .len(),
        6
    );
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    assert!(!rig.github.pulls()[0].draft);
    let allowed = record(&rig, &tasks[0])
        .await
        .allowed_of(&["1.1".parse().unwrap()])
        .clone();
    assert_eq!(allowed.len(), 6);
    for path in [
        "Cargo.toml",
        "tests/one.txt",
        "tests/two.txt",
        "tests/three.txt",
        "tests/four.txt",
        "tests/five.txt",
    ] {
        assert!(allowed.contains(&Subject::Path(path.parse().unwrap())), "{allowed:?}");
    }
}

#[tokio::test]
async fn legacy_pending_per_file_questions_resume_after_the_daemon_restarts() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    // An older daemon wrote a positional per-file question, without versioned membership.
    let entry = agent_core::questions::Entry::new(NonZeroU32::MIN, "Allow tests/existing.txt?")
        .unwrap()
        .recommend("refuse")
        .unwrap();
    let legacy = QuestionsFile::new("Checks before the review", vec![entry]).unwrap();
    std::fs::write(rig.home.questions_file(&tasks[0], NonZeroU32::MIN), legacy.render()).unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "ALLOW this file").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    assert_eq!(
        record(&rig, &tasks[0]).await.allowed_of(&["1.1".parse().unwrap()]),
        [Subject::Path("tests/existing.txt".parse().unwrap())]
    );
    assert!(!rig.github.pulls()[0].draft);
}

#[tokio::test]
async fn refusing_a_protected_path_sends_it_back_until_the_team_restores_it() {
    let mut rig = checking_rig(
        "script:protected,questions,done,script:restore-protected",
        2,
        SILENT,
        SILENT,
    )
    .await;
    scripts(&rig);
    script(
        &rig,
        "restore-protected",
        "git checkout main -- ci/gate.sh\ngit add ci/gate.sh\ncommit -m 'Restore the protected gate'\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "refuse").await;
    reviews_asked(&rig).await;
    let back = rig.prompt(&tasks[0], 4).await;
    rig.stop().await.unwrap();
    assert!(
        back.contains("refused to allow") && back.contains("ci/gate.sh"),
        "{back}"
    );
    assert_eq!(record(&rig, &tasks[0]).await.allowed_of(&["1.1".parse().unwrap()]), []);
}

#[tokio::test]
async fn task_allowances_reach_review_without_questions_and_survive_daemon_restart() {
    let mut rig = checking_rig("script:edit-test,questions", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;
    let list = format!("Allow: tests/existing.txt\nAllow: ci/gate.sh\n{ONE}");
    let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    let questions = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    rig.wait_for("review or checks question", || {
        questions.exists() || matches!(phase(&rig), ItemPhase::InReview { .. })
    })
    .await;
    assert!(
        !questions.exists(),
        "task-covered tests should reach review without a question"
    );
    reviews_asked(&rig).await;
    let expected = rig.state().team(&team).unwrap().allowances().to_vec();
    rig.stop().await.unwrap();
    rig.start().await;
    assert_eq!(rig.state().team(&team).unwrap().allowances(), expected);
    assert_eq!(record(&rig, &tasks[0]).await.allowed_of(&["1.1".parse().unwrap()]), []);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn preallowed_paths_do_not_disclose_markers_or_cover_other_changed_tests() {
    let mut rig = checking_rig("script:allowed-marker,questions", 0, SILENT, SILENT).await;
    for name in ["tests/allowed.rs", "tests/other.rs", "tests/third.rs"] {
        std::fs::write(rig.repo.join(name), "fn original() {}\n").unwrap();
    }
    git(&rig.repo, &["add", "tests"]);
    git(&rig.repo, &["commit", "-qm", "Seed test files"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "allowed-marker",
        "printf '#[ignore]\\nfn changed() {}\\n' > tests/allowed.rs\nprintf 'fn changed() {}\\n' > tests/other.rs\nprintf 'fn changed() {}\\n' > tests/third.rs\ngit add tests\ncommit -m 'Change tests and add a marker'\n",
    );
    rig.start().await;
    let list = format!("Allow: tests/allowed.rs\n{ONE}");
    let (_, tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let file = questions_of(&rig, &tasks[0], 1);
    assert_eq!(file.entries().len(), 2, "one edited-test group and one marker group");
    let record = record(&rig, &tasks[0]).await;
    let asked = record.asked.unwrap();
    assert_eq!(
        asked.subjects,
        vec![
            Subject::Path("tests/other.rs".parse().unwrap()),
            Subject::Path("tests/third.rs".parse().unwrap()),
            Subject::Path("tests/allowed.rs".parse().unwrap())
        ]
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn task_allowances_cover_version_and_golden_changes_in_successive_rounds() {
    let mut rig = checking_rig("script:preallow-round", 2, APPROVE, APPROVE).await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace(
            "protected_paths = [\"ci/\"]",
            "protected_paths = [\"ci/\", \"Cargo.toml\"]",
        ),
    )
    .unwrap();
    std::fs::write(rig.repo.join("Cargo.toml"), "version = \"0.1.0\"\n").unwrap();
    std::fs::write(rig.repo.join("tests/prompt.golden"), "original\n").unwrap();
    git(&rig.repo, &["add", "Cargo.toml", "tests/prompt.golden"]);
    git(&rig.repo, &["commit", "-qm", "Seed version and prompt golden"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "preallow-round",
        "if grep -q '0.1.0' Cargo.toml; then version=0.2.0; else version=0.3.0; fi\nprintf 'version = \"%s\"\\n' \"$version\" > Cargo.toml\ncat Cargo.toml > tests/prompt.golden\ngit add Cargo.toml tests/prompt.golden\ncommit -m 'Raise version and replace golden'\n",
    );
    rig.start().await;
    let list = format!("Allow: Cargo.toml\nAllow: tests/*.golden\n{}", super::rig::CHAIN);
    let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    rig.item_where("1.2", "second round merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();
    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 2);
    for pull in pulls {
        assert!(pull.body.contains("## Allowed beforehand"), "{}", pull.body);
        assert!(
            pull.body
                .contains("[`Cargo.toml`](https://github.com/octo/example/blob/")
                && pull.body.contains("/Cargo.toml) — `Allow: Cargo.toml`"),
            "{}",
            pull.body
        );
        assert!(
            pull.body
                .contains("[`tests/prompt.golden`](https://github.com/octo/example/blob/")
                && pull.body.contains("/tests/prompt.golden) — `Allow: tests/*.golden`"),
            "{}",
            pull.body
        );
    }
    assert_eq!(rig.state().team(&team).unwrap().allowances().len(), 2);
    for task in tasks {
        assert!(!rig.home.questions_file(&task, NonZeroU32::MIN).exists());
    }
}

#[tokio::test]
async fn a_published_pull_names_the_human_allowance() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let settings = Settings::load(&rig.home).await.unwrap();
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let mut daemon = crate::daemon::owner::fixture::Daemon::new(&rig.state(), None);
    daemon.home = rig.home.clone();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.refresh_descriptions(&pulls, &team).await.unwrap();
    let body = rig.github.pulls()[0].body.clone();
    assert!(
        body.contains("## Allowed by the human") && body.contains("/tests/existing.txt)"),
        "{body}"
    );

    std::fs::write(rig.home.checks_file(&tasks[0]), "not a checks record").unwrap();
    owner.refresh_descriptions(&pulls, &team).await.unwrap();
    let body = rig.github.pulls()[0].body.clone();
    assert!(!body.contains("## Allowed by the human"), "{body}");
}

#[tokio::test]
async fn the_human_allowances_follow_the_preallowed_paths_section() {
    let mut rig = checking_rig("script:edit-both-tests,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    std::fs::write(rig.repo.join("tests/other.txt"), "x\ny\nz\n").unwrap();
    git(&rig.repo, &["add", "tests/other.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed another test"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "edit-both-tests",
        "sed -i 2d tests/existing.txt\nsed -i 2d tests/other.txt\ngit add tests/existing.txt tests/other.txt\ncommit -m 'Change two existing tests'\n",
    );
    rig.start().await;

    let list = format!("Allow: tests/existing.txt\n{ONE}");
    let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let settings = Settings::load(&rig.home).await.unwrap();
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let mut daemon = crate::daemon::owner::fixture::Daemon::new(&rig.state(), None);
    daemon.home = rig.home.clone();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.refresh_descriptions(&pulls, &team).await.unwrap();
    let body = rig.github.pulls()[0].body.clone();
    let beforehand = body.find("## Allowed beforehand").expect("Allowed beforehand section");
    let human = body
        .find("## Allowed by the human")
        .expect("Allowed by the human section");
    assert!(beforehand < human, "{body}");
    let between = body.get(beforehand..human).expect("sections are in order");
    let after = body.get(human..).expect("human section follows");
    assert!(!between.contains("\n## "), "{body}");
    assert!(between.contains("/tests/existing.txt)"), "{body}");
    assert!(after.contains("/tests/other.txt)"), "{body}");
}

#[tokio::test]
async fn a_mixed_first_check_asks_only_the_human_part_before_the_team_fixes_the_rest() {
    let mut rig = checking_rig("script:mixed-first,questions,done,script:add-test", 2, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "mixed-first",
        "sed -i 2d tests/existing.txt\necho 'fn a() {}' > src/a.txt\ngit add tests/existing.txt src/a.txt\ncommit -m 'Change the existing test and add code'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;
    let before = record(&rig, &tasks[0]).await;
    assert_eq!(before.passes_of(&["1.1".parse().unwrap()]), 0);
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let file = questions_of(&rig, &tasks[0], 1);
    assert_eq!(
        before.asked.as_ref().unwrap().subjects,
        [Subject::Path("tests/existing.txt".parse().unwrap())],
    );
    assert_eq!(file.entries().len(), 1);
    assert!(file.title().unwrap().contains("[checks:v1]"));
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 0);

    rig.stop().await.unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    let team_pass = rig.prompt(&tasks[0], 4).await;
    let after = record(&rig, &tasks[0]).await;
    let member = rig.state().find_task(&tasks[0]).unwrap().member.clone();
    rig.stop().await.unwrap();

    assert!(team_pass.contains("THE ROUND IS NOT READY FOR ITS REVIEW (pull request #1, check 1)"));
    assert!(team_pass.contains("Test-First: not possible"));
    assert!(!team_pass.contains("`tests/existing.txt`"));
    assert_eq!(after.passes_of(&["1.1".parse().unwrap()]), 1);
    assert_eq!(
        after.allowed_of(&["1.1".parse().unwrap()]),
        [Subject::Path("tests/existing.txt".parse().unwrap())]
    );
    assert_eq!(after.asked, None);
    assert_eq!(member.questions().len(), 1);
    assert_eq!(rig.runs(&tasks[0]), 4);
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 1);
}

#[tokio::test]
async fn allowing_the_human_part_of_a_mixed_check_does_not_allow_a_suppression_the_question_did_not_name() {
    let mut rig = checking_rig("script:suppress-gate,questions,done,script:add-test", 2, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "suppress-gate",
        "echo '# shellcheck disable=SC2086' >> ci/gate.sh\ngit add ci/gate.sh\ncommit -m 'Change the gate'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    assert_eq!(
        record(&rig, &tasks[0]).await.asked.as_ref().unwrap().subjects,
        [Subject::Path("ci/gate.sh".parse().unwrap())],
    );
    answer(&rig, &tasks[0], 1, "allow").await;
    let team_pass = rig.prompt(&tasks[0], 4).await;
    let after = record(&rig, &tasks[0]).await;
    let reviews = rig.github.calls("POST", "/graphql").len();
    rig.stop().await.unwrap();

    assert!(team_pass.contains("check 1)"), "{team_pass}");
    assert!(team_pass.contains("ci/gate.sh"), "{team_pass}");
    assert_eq!(after.passes_of(&["1.1".parse().unwrap()]), 1);
    assert_eq!(reviews, 0);
}

#[tokio::test]
async fn the_human_part_answered_in_a_mixed_check_keeps_the_team_returns_used_before_it() {
    let mut rig = checking_rig(
        "script:code-only,script:protected,questions,done,script:add-test",
        2,
        SILENT,
        SILENT,
    )
    .await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    assert_eq!(record(&rig, &tasks[0]).await.passes_of(&["1.1".parse().unwrap()]), 1);
    answer(&rig, &tasks[0], 1, "allow").await;
    let second_return = rig.prompt(&tasks[0], 5).await;
    reviews_asked(&rig).await;
    let after = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert!(second_return.contains("check 2)"), "{second_return}");
    assert_eq!(after.passes_of(&["1.1".parse().unwrap()]), 2);
}

#[tokio::test]
async fn a_path_the_team_changes_again_after_the_human_allowed_it_is_asked_again_before_the_review() {
    let mut rig = checking_rig("script:mixed-first,questions,done,script:edit-again", 2, SILENT, SILENT).await;
    scripts(&rig);
    script(
        &rig,
        "mixed-first",
        "sed -i 2d tests/existing.txt\necho 'fn a() {}' > src/a.txt\ngit add tests/existing.txt src/a.txt\ncommit -m 'Change the existing test and add code'\n",
    );
    script(
        &rig,
        "edit-again",
        "sed -i 2d tests/existing.txt\necho case > tests/new.txt\ngit add tests/existing.txt tests/new.txt\ncommit -m 'Change the existing test again and add a test'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    let after = record(&rig, &tasks[0]).await;
    let reviews = rig.github.calls("POST", "/graphql").len();
    rig.stop().await.unwrap();

    assert_eq!(
        after.asked.as_ref().unwrap().subjects,
        [Subject::Path("tests/existing.txt".parse().unwrap())],
    );
    assert_eq!(after.allowed_of(&["1.1".parse().unwrap()]), []);
    assert_eq!(reviews, 0);
}

// ---- findings about commits: asked once, kept for the item ------------------------------------------------------------

/// The scripts of the commits that take lines out of a test that a `RED:` commit froze: two commits, neither of them a
/// `TEST-FIX:`, then a third that a fix pass adds, and code that touches no test.
fn frozen_test_scripts(rig: &Rig) {
    script(
        rig,
        "two-edits",
        "printf 'x\\ny\\nz\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: a test'\necho 'fn a() {}' > src/a.txt\nsed -i 1d tests/new.txt\ngit add src/a.txt tests/new.txt\ncommit -m 'GREEN: code a, tidied test'\nsed -i 1d tests/new.txt\ngit add tests/new.txt\ncommit -m 'Tidy the test once more'\n",
    );
    script(
        rig,
        "third-edit",
        "printf 'w\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'Tidy the test a third time'\n",
    );
    script(
        rig,
        "more-code",
        "echo 'fn b() {}' > src/b.txt\ngit add src/b.txt\ncommit -m 'Add more code'\n",
    );
}

/// Whether the second question of `task` is written and the record already waits on it: the daemon writes the file before
/// it saves the record, so a test that reads the record must wait for both.
fn second_question_recorded(rig: &Rig, task: &TaskId) -> bool {
    let second = NonZeroU32::new(2).unwrap();
    rig.home.questions_file(task, second).exists()
        && std::fs::read_to_string(rig.home.checks_file(task)).is_ok_and(|text| {
            serde_json::from_str::<ChecksRecord>(&text)
                .is_ok_and(|record| record.asked.is_some_and(|asked| asked.number == second))
        })
}

/// The commit of `task`'s worktree whose subject starts with `subject`.
fn commit_of(rig: &Rig, task: &TaskId, subject: &str) -> agent_core::state::CommitId {
    git(
        &rig.worktree(task),
        &["log", "-1", "--format=%H", &format!("--grep=^{subject}")],
    )
    .parse()
    .unwrap()
}

/// The findings about the commits `commits` that took lines out of `tests/new.txt`, in the order the record keeps them.
fn edits_of(commits: &[&agent_core::state::CommitId]) -> Vec<Subject> {
    let mut edits: Vec<Subject> = commits.iter().map(|commit| edit_of(commit)).collect();
    edits.sort();
    edits
}

/// The finding about the commit `commit` that took lines out of `tests/new.txt`.
fn edit_of(commit: &agent_core::state::CommitId) -> Subject {
    Subject::Commit {
        commit: commit.clone(),
        path: "tests/new.txt".parse().unwrap(),
    }
}

// Rule: the commits a team cannot repair are asked at once, all in one question, and the round is not sent back for them.
#[tokio::test]
async fn two_published_commits_that_edit_a_frozen_test_get_one_question_and_no_bounce() {
    let mut rig = checking_rig("script:two-edits,questions,done", 2, SILENT, SILENT).await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let (first, second) = (
        commit_of(&rig, &tasks[0], "GREEN"),
        commit_of(&rig, &tasks[0], "Tidy the test once more"),
    );
    let file = questions_of(&rig, &tasks[0], 1);
    let kept = record(&rig, &tasks[0]).await;
    let second_prompt = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    // One question names both commits, with the subject and the author of each.
    assert_eq!(file.entries().len(), 1);
    assert_eq!(file.entries()[0].title(), "Commits that changed frozen tests: 2");
    let body = file.entries()[0].body();
    assert!(
        body.contains("Tidy the test once more\" by claude-1 (team-agents)"),
        "{body}"
    );
    assert!(
        body.contains("GREEN: code a, tidied test\" by claude-1 (team-agents)"),
        "{body}"
    );
    assert_eq!(
        kept.asked.as_ref().unwrap().subjects,
        [edit_of(&first), edit_of(&second)]
    );
    // The team was not sent back, and no pass was spent.
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
    assert_eq!(kept.sent, None);
    assert!(!second_prompt.contains("THE ROUND IS NOT READY"), "{second_prompt}");
    assert_eq!(rig.runs(&tasks[0]), 2);
    assert_eq!(rig.state().team(&team).unwrap().reviewers(), []);
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}

// Rule: `allow` lets the round go to its review, and the commits and their paths are kept for the item.
#[tokio::test]
async fn allowing_the_commits_starts_the_review_and_keeps_each_commit_and_path_for_the_item() {
    let mut rig = checking_rig("script:two-edits,questions,done", 2, SILENT, SILENT).await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let (first, second) = (
        commit_of(&rig, &tasks[0], "GREEN"),
        commit_of(&rig, &tasks[0], "Tidy the test once more"),
    );
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), edits_of(&[&first, &second]));
    assert_eq!(kept.refused_of(&["1.1".parse().unwrap()]), []);
    assert_eq!(kept.asked, None);
    assert_eq!(rig.runs(&tasks[0]), 3);
}

// Rule: what was allowed holds through a fix pass with new commits elsewhere: no second question, no bounce.
#[tokio::test]
async fn a_fix_pass_with_other_commits_asks_nothing_again_and_sends_nothing_back() {
    let mut rig = checking_rig(
        "script:two-edits,questions,done,fix-script:more-code",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.item_where("1.1", "approved or merged", |phase| {
        matches!(phase, ItemPhase::Approved { .. } | ItemPhase::Done { .. })
    })
    .await;
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap()).exists());
    assert_eq!(kept.asked, None);
    assert_eq!(kept.sent, None);
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]).len(), 2);
}

// Rule: a new commit that edits a frozen test is a new finding: it is asked alone, and says what was allowed before.
#[tokio::test]
async fn a_new_commit_in_a_fix_pass_is_asked_alone_and_the_question_says_what_was_allowed_before() {
    let mut rig = checking_rig(
        "script:two-edits,questions,done,fix-script:third-edit,questions,done",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    let (first, second, third) = (
        commit_of(&rig, &tasks[0], "GREEN"),
        commit_of(&rig, &tasks[0], "Tidy the test once more"),
        commit_of(&rig, &tasks[0], "Tidy the test a third time"),
    );
    let file = questions_of(&rig, &tasks[0], 2);
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert_eq!(kept.asked.as_ref().unwrap().subjects, [edit_of(&third)]);
    assert_eq!(file.entries().len(), 1);
    let body = file.entries()[0].body();
    assert!(body.contains("Already settled for this item"), "{body}");
    for earlier in [&first, &second] {
        let short: String = earlier.as_str().chars().take(7).collect();
        assert!(body.contains(&format!("- commit {short} in `tests/new.txt`")), "{body}");
    }
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), edits_of(&[&first, &second]));
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
}

// Rule: the answer is kept in the record, so a daemon that restarts before the answer takes it all the same.
#[tokio::test]
async fn the_answer_about_commits_is_kept_across_a_restart_of_the_daemon() {
    let mut rig = checking_rig("script:two-edits,questions,done", 2, SILENT, SILENT).await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    rig.start().await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]).len(), 2);
    assert_eq!(kept.asked, None);
    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap()).exists());
}

// Rule: a refusal about commits is kept and sends nothing back: the team cannot undo a commit that is in the branch.
#[tokio::test]
async fn a_refusal_about_commits_sends_nothing_back_and_is_kept() {
    let mut rig = checking_rig("script:two-edits,questions,done", 2, SILENT, SILENT).await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let (first, second) = (
        commit_of(&rig, &tasks[0], "GREEN"),
        commit_of(&rig, &tasks[0], "Tidy the test once more"),
    );
    answer(&rig, &tasks[0], 1, "refuse").await;
    reviews_asked(&rig).await;
    let answered = rig.prompt(&tasks[0], 3).await;
    rig.stop().await.unwrap();

    assert!(
        answered.contains("THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS"),
        "{answered}"
    );
    assert!(!answered.contains("THE ROUND IS NOT READY"), "{answered}");
    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(kept.refused_of(&["1.1".parse().unwrap()]), edits_of(&[&first, &second]));
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), []);
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
    assert_eq!(kept.sent, None);
    assert_eq!(rig.runs(&tasks[0]), 3);
    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap()).exists());
    assert!(!rig.github.pulls()[0].draft);
}

// Rule: a file the human allowed before findings had a subject of their own — a record that an earlier daemon wrote —
// covers the commits that were in the round then: they are kept as they are, not asked again.
#[tokio::test]
async fn a_file_allowed_in_a_record_of_an_earlier_daemon_covers_the_commits_already_in_the_round() {
    let mut rig = checking_rig("script:two-edits,questions,done", 2, SILENT, SILENT).await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let (first, second) = (
        commit_of(&rig, &tasks[0], "GREEN"),
        commit_of(&rig, &tasks[0], "Tidy the test once more"),
    );
    rig.stop().await.unwrap();
    // What the earlier daemon had written: the file is allowed, with no head, and no question waits.
    std::fs::write(
        rig.home.checks_file(&tasks[0]),
        r#"{"items":{"1.1":{"passes":0,"allowed":[{"path":"tests/new.txt"}]}}}"#,
    )
    .unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(
        kept.allowed_of(&["1.1".parse().unwrap()]),
        [
            Subject::Path("tests/new.txt".parse().unwrap()),
            edits_of(&[&first, &second])[0].clone(),
            edits_of(&[&first, &second])[1].clone(),
        ]
    );
    assert_eq!(kept.asked, None);
    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap()).exists());
}

// Rule: a `TEST-FIX:` commit that also touches a file that is not a test is no test fix: it is a finding about its commit.
#[tokio::test]
async fn a_test_fix_that_also_changes_code_is_a_finding_about_its_commit_and_is_asked() {
    let mut rig = checking_rig("script:fix-with-code,questions,done", 2, SILENT, SILENT).await;
    script(
        &rig,
        "fix-with-code",
        "printf 'x\\ny\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: a test'\nprintf 'x\\nz\\n' > tests/new.txt\necho 'fn a() {}' > src/a.txt\ngit add tests/new.txt src/a.txt\ncommit -m 'TEST-FIX: the second line was wrong, and the code'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let fix = commit_of(&rig, &tasks[0], "TEST-FIX");
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert_eq!(kept.asked.as_ref().unwrap().subjects, [edit_of(&fix)]);
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
}

/// What a record of an earlier daemon decides: the round of `two-edits` is asked, the daemon stops, `legacy` is the
/// record it finds in its place, the human answers and the review starts; then the team adds a third edit of the frozen
/// test in a fix pass. Returns the record and the question that the third edit raised.
async fn a_legacy_record_and_then_a_new_edit(
    legacy: &str,
) -> (ChecksRecord, QuestionsFile, [agent_core::state::CommitId; 3]) {
    let mut rig = checking_rig(
        "script:two-edits,questions,done,fix-script:third-edit,questions,done",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    frozen_test_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    std::fs::write(rig.home.checks_file(&tasks[0]), legacy).unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    let commits = [
        commit_of(&rig, &tasks[0], "GREEN"),
        commit_of(&rig, &tasks[0], "Tidy the test once more"),
        commit_of(&rig, &tasks[0], "Tidy the test a third time"),
    ];
    let file = questions_of(&rig, &tasks[0], 2);
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();
    (kept, file, commits)
}

// Rule (review finding 6): what a file's allowance written before commit subjects covers is the commits that were in the
// round then; a commit added after it is a new finding and is asked alone.
#[tokio::test]
async fn a_file_allowed_without_a_head_covers_the_commits_of_that_day_and_not_a_later_one() {
    let (kept, file, [first, second, third]) =
        a_legacy_record_and_then_a_new_edit(r#"{"items":{"1.1":{"passes":0,"allowed":[{"path":"tests/new.txt"}]}}}"#)
            .await;

    assert_eq!(kept.asked.as_ref().unwrap().subjects, [edit_of(&third)]);
    assert_eq!(file.entries().len(), 1);
    let allowed = kept.allowed_of(&["1.1".parse().unwrap()]);
    assert!(
        allowed.contains(&edit_of(&first)) && allowed.contains(&edit_of(&second)),
        "{allowed:?}"
    );
    assert!(!allowed.contains(&edit_of(&third)));
}

// Rule (review finding 7): a file refused before commit subjects is a refusal of the commits that were in the round
// then, which are neither asked again nor sent back, and a commit added after it is asked alone.
#[tokio::test]
async fn a_file_refused_without_a_head_is_a_refusal_of_the_commits_of_that_day_and_not_a_later_one() {
    let (kept, file, [first, second, third]) = a_legacy_record_and_then_a_new_edit(
        r#"{"items":{"1.1":{"passes":0,"allowed":[],"refused":[{"path":"tests/new.txt"}]}}}"#,
    )
    .await;

    assert_eq!(kept.asked.as_ref().unwrap().subjects, [edit_of(&third)]);
    assert_eq!(file.entries().len(), 1);
    let refused = kept.refused_of(&["1.1".parse().unwrap()]);
    assert!(
        refused.contains(&edit_of(&first)) && refused.contains(&edit_of(&second)),
        "{refused:?}"
    );
    assert_eq!(kept.sent, None);
}

// ---- findings about commits across the parts of a split ---------------------------------------------------------------

/// Whether question number `number` of `task` is written and the record already waits on it.
fn question_recorded(rig: &Rig, task: &TaskId, number: u32) -> bool {
    let number = NonZeroU32::new(number).unwrap();
    rig.home.questions_file(task, number).exists()
        && std::fs::read_to_string(rig.home.checks_file(task)).is_ok_and(|text| {
            serde_json::from_str::<ChecksRecord>(&text)
                .is_ok_and(|record| record.asked.is_some_and(|asked| asked.number == number))
        })
}

/// The text a human answers the lead's question with to split item 1.1 into two parts.
fn two_part_split() -> String {
    let parts = (0..2)
        .map(|index| {
            serde_json::json!({
                "title": format!("Part {index}"), "delivers": format!("Independent part {index}"),
                "checks": format!("Read part {index}"), "depends_on": if index == 0 { vec![] } else { vec!["a"] }
            })
        })
        .collect::<Vec<_>>();
    format!(
        "split\n```json\n{}\n```",
        serde_json::json!({"parent": "1.1", "parts": parts})
    )
}

// Rule: what the human allowed for the item holds in the next part of a split, and a commit that part adds is asked alone,
// with what was allowed before said in the question.
#[tokio::test]
async fn what_was_allowed_in_one_part_holds_in_the_next_and_a_new_commit_is_asked_alone() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "ask,checks-lead"),
            normal("claude-1", "script:part-a,script:part-b"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = text.replace("fix_passes = 5", "fix_passes = 5\ncheck_passes = 2");
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{text}[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"
        ),
    )
    .unwrap();
    for (name, body) in [("tests/existing.txt", "a\nb\nc\n"), ("src/code.txt", "code\n")] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the tests and the code"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    for (name, file) in [("part-a", "tests/new.txt"), ("part-b", "tests/other.txt")] {
        script(
            &rig,
            name,
            &format!(
                "printf 'x\\ny\\nz\\n' > {file}\ngit add {file}\ncommit -m 'RED: a test of {name}'\nsed -i 1d {file}\ngit add {file}\ncommit -m 'Tidy the test of {name}'\n"
            ),
        );
    }
    rig.start().await;

    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers: crate::daemon::owner::fixture::answers(&[(1, &two_part_split())]),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    // The first part is asked about its one commit that edits a frozen test, and the human allows it.
    rig.wait_for("the question about the first part", || {
        question_recorded(&rig, &tasks[0], 2)
    })
    .await;
    let first_part = record(&rig, &tasks[0]).await.asked.unwrap().subjects;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 2, "allow").await;
    // The second part has a commit of its own that edits a frozen test: that one alone is asked, and the question says
    // what was allowed in the first part.
    rig.wait_for("the question about the second part", || {
        question_recorded(&rig, &tasks[0], 3)
    })
    .await;
    let kept = record(&rig, &tasks[0]).await;
    let file = questions_of(&rig, &tasks[0], 3);
    rig.stop().await.unwrap();

    assert_eq!(first_part.len(), 1, "{first_part:?}");
    let asked = kept.asked.as_ref().unwrap().subjects.clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_ne!(asked, first_part);
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), first_part);
    let body = file.entries()[0].body();
    assert!(body.contains("Already settled for this item"), "{body}");
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
}

/// A team of a lead and a member whose item 1.1 is split into two parts, with the checks table: the member's first part
/// edits a frozen test of `tests/new.txt` and its second one a frozen test of `tests/other.txt`, each in a commit of its own.
async fn team_with_two_parts_and_the_checks() -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "ask,checks-lead"),
            normal("claude-1", "script:part-a,script:part-b"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = text.replace("fix_passes = 5", "fix_passes = 5\ncheck_passes = 2");
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{text}[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"
        ),
    )
    .unwrap();
    for (name, body) in [("tests/existing.txt", "a\nb\nc\n"), ("src/code.txt", "code\n")] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the tests and the code"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    for (name, file) in [("part-a", "tests/new.txt"), ("part-b", "tests/other.txt")] {
        script(
            &rig,
            name,
            &format!(
                "printf 'x\\ny\\nz\\n' > {file}\ngit add {file}\ncommit -m 'RED: a test of {name}'\nsed -i 1d {file}\ngit add {file}\ncommit -m 'Tidy the test of {name}'\n"
            ),
        );
    }
    rig
}

// Rule (review finding 8): what the human refused in one part is kept in the next, and a commit that part adds is asked alone.
#[tokio::test]
async fn what_was_refused_in_one_part_is_kept_in_the_next_and_a_new_commit_is_asked_alone() {
    let mut rig = team_with_two_parts_and_the_checks().await;
    rig.start().await;

    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers: crate::daemon::owner::fixture::answers(&[(1, &two_part_split())]),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.wait_for("the question about the first part", || {
        question_recorded(&rig, &tasks[0], 2)
    })
    .await;
    let first_part = record(&rig, &tasks[0]).await.asked.unwrap().subjects;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 2, "refuse").await;
    rig.wait_for("the question about the second part", || {
        question_recorded(&rig, &tasks[0], 3)
    })
    .await;
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert_eq!(first_part.len(), 1, "{first_part:?}");
    let asked = kept.asked.as_ref().unwrap().subjects.clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_ne!(asked, first_part);
    assert_eq!(kept.refused_of(&["1.1".parse().unwrap()]), first_part);
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), []);
    // Nothing was sent back to the team for the refusal: no pass was spent.
    assert_eq!(kept.passes_of(&["1.1".parse().unwrap()]), 0);
    assert_eq!(kept.sent, None);
}

// Rule (review findings 13 and 14): an answer an earlier daemon wrote for a file that has no finding at the first look is
// bounded at that look too, so that a frozen-test commit added to that file later is asked and not inherited.
#[tokio::test]
async fn a_legacy_answer_about_a_file_with_no_finding_yet_does_not_cover_a_commit_added_later() {
    let mut rig = checking_rig(
        "script:edit-other,questions,done,fix-script:edit-new,questions,done",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    script(
        &rig,
        "edit-other",
        "printf 'x\\ny\\nz\\n' > tests/other.txt\ngit add tests/other.txt\ncommit -m 'RED: another test'\nsed -i 1d tests/other.txt\ngit add tests/other.txt\ncommit -m 'Tidy the other test'\n",
    );
    script(
        &rig,
        "edit-new",
        "printf 'x\\ny\\nz\\n' > tests/new.txt\ngit add tests/new.txt\ncommit -m 'RED: a new test'\nsed -i 1d tests/new.txt\ngit add tests/new.txt\ncommit -m 'Tidy the new test'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    // What an earlier daemon had written: both files allowed with no head. At the first look only `tests/other.txt` has a
    // finding; `tests/new.txt` has none yet.
    std::fs::write(
        rig.home.checks_file(&tasks[0]),
        r#"{"items":{"1.1":{"passes":0,"allowed":[{"path":"tests/new.txt"},{"path":"tests/other.txt"}]}}}"#,
    )
    .unwrap();
    rig.start().await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    let added = commit_of(&rig, &tasks[0], "Tidy the new test");
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert_eq!(
        kept.asked.as_ref().unwrap().subjects,
        [Subject::Commit {
            commit: added,
            path: "tests/new.txt".parse().unwrap()
        }]
    );
}

// ---- a file the human refused, changed again by the team ---------------------------------------------------------------

/// The scripts of a round that edits an existing test after a `RED:` commit touched it, and of the commit a fix pass adds
/// to the same file.
fn refused_file_scripts(rig: &Rig) {
    script(
        rig,
        "red-edit",
        "echo d >> tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'RED: touch the test'\nsed -i 2d tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Tidy the test'\n",
    );
    script(
        rig,
        "edit-more",
        "sed -i 1d tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Tidy the test again'\n",
    );
}

/// Answers every question of the file number `number` of `task` with the verdict `text`.
async fn answer_every(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let count = u32::try_from(questions_of(rig, task, number).entries().len()).unwrap();
    let answers = AnswerList::try_from(
        (1..=count)
            .map(|question| AnswerInput {
                question: NonZeroU32::new(question).unwrap(),
                verdict: Verdict::from_text(text).unwrap().unwrap(),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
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
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// The file the scripts of [`refused_file_scripts`] change.
fn existing() -> Subject {
    Subject::Path("tests/existing.txt".parse().unwrap())
}

// Rule: a file the human refused that the team changes again by a new commit is asked about again, and `allow` starts the
// review.
#[tokio::test]
async fn a_refused_file_that_a_later_commit_changes_is_asked_again_and_allowing_it_starts_the_review() {
    let mut rig = checking_rig(
        "script:red-edit,questions,done,script:edit-more,questions,done",
        5,
        SILENT,
        SILENT,
    )
    .await;
    refused_file_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer_every(&rig, &tasks[0], 1, "refuse").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    let asked = record(&rig, &tasks[0]).await;
    let file = questions_of(&rig, &tasks[0], 2);
    let item = ["1.1".parse().unwrap()];

    assert!(asked.asked.as_ref().unwrap().subjects.contains(&existing()));
    assert!(!asked.refused_of(&item).contains(&existing()));
    // One question for the file and one for the new commit alone: the commit the refusal covered is not asked again.
    let bodies: Vec<&str> = file.entries().iter().map(agent_core::questions::Entry::body).collect();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(bodies[0].contains("`tests/existing.txt`"), "{}", bodies[0]);
    assert!(
        bodies[1].contains("\"Tidy the test again\"") && !bodies[1].contains("\"Tidy the test\""),
        "{}",
        bodies[1]
    );

    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer_every(&rig, &tasks[0], 2, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
    assert!(record(&rig, &tasks[0]).await.allowed_of(&item).contains(&existing()));
}

// Rule: when the human refuses the file again, the round goes back to the team, and the file is not asked about again until
// another commit changes it.
#[tokio::test]
async fn a_file_refused_again_after_a_later_commit_goes_back_to_the_team_and_is_not_asked_until_it_changes() {
    let mut rig = checking_rig(
        "script:red-edit,questions,done,script:edit-more,questions,done",
        5,
        SILENT,
        SILENT,
    )
    .await;
    refused_file_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer_every(&rig, &tasks[0], 1, "refuse").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer_every(&rig, &tasks[0], 2, "refuse").await;
    // The team makes no change in its next pass; the checks look again and send it back once more.
    let back = rig.prompt(&tasks[0], 8).await;
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert!(back.contains("THE ROUND IS NOT READY FOR ITS REVIEW"), "{back}");
    assert!(back.contains("`tests/existing.txt`"), "{back}");
    assert!(kept.refused_of(&["1.1".parse().unwrap()]).contains(&existing()));
    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(3).unwrap()).exists());
}

// Rule: a refused file that no commit changed after the refusal goes back to the team and nothing is asked, as before.
#[tokio::test]
async fn a_refused_file_with_no_later_commit_goes_back_to_the_team_and_nothing_is_asked() {
    let mut rig = checking_rig("script:red-edit,questions,done,done", 5, SILENT, SILENT).await;
    refused_file_scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer_every(&rig, &tasks[0], 1, "refuse").await;
    let back = rig.prompt(&tasks[0], 5).await;
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert!(back.contains("THE ROUND IS NOT READY FOR ITS REVIEW"), "{back}");
    assert!(kept.refused_of(&["1.1".parse().unwrap()]).contains(&existing()));
    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap()).exists());
}

#[tokio::test]
async fn reported_checks_resume_without_repeating_the_developer_rules() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    let prompt = rig.kept_prompt(&tasks[0], 3);
    assert!(
        prompt.contains("THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS"),
        "{prompt}"
    );
    assert!(prompt.contains("# YOUR SESSION GOES ON"), "{prompt}");
    assert!(!prompt.contains("# Rust developer rules"), "{prompt}");
    assert!(!prompt.contains("## Your item"), "{prompt}");
}

// Rule: an allowed test file that a fix pass only adds lines to is not asked again: the allowance holds while it gains lines.
#[tokio::test]
async fn an_allowed_test_file_that_only_gains_lines_in_a_fix_pass_is_not_asked_again() {
    let mut rig = checking_rig(
        "script:mixed-first,questions,done,fix-script:add-case",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    scripts(&rig);
    script(
        &rig,
        "mixed-first",
        "sed -i 2d tests/existing.txt\necho 'fn a() {}' > src/a.txt\ngit add tests/existing.txt src/a.txt\ncommit -m 'Change the existing test and add code'\n",
    );
    script(
        &rig,
        "add-case",
        "echo 'case' >> tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Add a case to the existing test' -m 'Test-First: not possible — stand-in'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.wait_for("the item approved, or a second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
            || matches!(phase(&rig), ItemPhase::Approved { .. } | ItemPhase::Done { .. })
    })
    .await;
    let kept = record(&rig, &tasks[0]).await;
    let approved = matches!(phase(&rig), ItemPhase::Approved { .. } | ItemPhase::Done { .. });
    rig.stop().await.unwrap();

    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap()).exists());
    assert_eq!(kept.asked, None);
    assert!(approved, "the item is not approved after the fix pass");
}

// Rule: an allowed test file that a fix pass takes another line out of is asked again, by name.
#[tokio::test]
async fn an_allowed_test_file_that_loses_another_line_is_asked_again() {
    let mut rig = checking_rig(
        "script:mixed-first,questions,done,fix-script:cut-line",
        2,
        CHANGES_ONCE,
        APPROVE,
    )
    .await;
    scripts(&rig);
    script(
        &rig,
        "mixed-first",
        "sed -i 2d tests/existing.txt\necho 'fn a() {}' > src/a.txt\ngit add tests/existing.txt src/a.txt\ncommit -m 'Change the existing test and add code'\n",
    );
    script(
        &rig,
        "cut-line",
        "sed -i 1d tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Tidy the existing test again'\n",
    );
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1, "allow").await;
    rig.wait_for("the second question of the checks", || {
        second_question_recorded(&rig, &tasks[0])
    })
    .await;
    let kept = record(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert_eq!(
        kept.asked.as_ref().unwrap().subjects,
        [Subject::Path("tests/existing.txt".parse().unwrap())],
    );
    assert_eq!(kept.allowed_of(&["1.1".parse().unwrap()]), []);
}

/// Publishes code and sibling tests with the supplied optional repository checks table.
async fn size_publication(checks: Option<&str>) -> String {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:size-patterns"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    if let Some(checks) = checks {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(rig.home.config_file(), format!("{config}\n{checks}\n")).unwrap();
    }
    script(
        &rig,
        "size-patterns",
        "mkdir -p src\nfor n in $(seq 1 10); do echo code; done > src/a.rs\nfor n in $(seq 1 100); do echo test; done > src/a_tests.rs\ngit add src/a.rs src/a_tests.rs\ncommit -m 'Add code and sibling tests'\n",
    );
    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    rig.github.pulls()[0].body.clone()
}

#[tokio::test]
async fn publication_size_excludes_configured_sibling_tests() {
    let body = size_publication(Some("[repos.example.checks]\ntest_paths = [\"*_tests.rs\"]")).await;
    assert!(body.contains("\n10 changed lines outside tests (PR-1)."), "{body}");
}

#[tokio::test]
async fn publication_size_without_checks_counts_sibling_tests_as_before() {
    let body = size_publication(None).await;
    assert!(body.contains("\n110 changed lines outside tests (PR-1)."), "{body}");
}

/// Publishes code and docs with the supplied repository rules file.
async fn size_publication_with_rules(rules: &str) -> String {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:size-patterns"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    std::fs::create_dir_all(rig.home.rules_dir()).unwrap();
    std::fs::write(rig.home.rules_dir().join("example.toml"), rules).unwrap();
    script(
        &rig,
        "size-patterns",
        "mkdir -p src docs\nfor n in $(seq 1 10); do echo code; done > src/a.rs\nfor n in $(seq 1 100); do echo doc; done > docs/a.md\ngit add src/a.rs docs/a.md\ncommit -m 'Add code and docs'\n",
    );
    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    rig.github.pulls()[0].body.clone()
}

#[tokio::test]
async fn publication_size_excludes_configured_repo_size_exclude() {
    let body = size_publication_with_rules("[repo]\nsize_exclude = [\"docs/\"]\n").await;
    assert!(body.contains("\n10 changed lines outside tests (PR-1)."), "{body}");
}

#[tokio::test]
async fn a_lead_that_ends_sleeping_after_the_relay_has_the_checks_question_put_to_the_human() {
    let mut rig = checking_rig("script:edit-test,sleep", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.notification_with("questions-1.md").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 2);
    let state = rig.state();
    let questions = state.team(&team).unwrap().find(&tasks[0]).unwrap().1.questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].number(), NonZeroU32::MIN);
    assert!(questions[0].is_open());
    assert_eq!(record(&rig, &tasks[0]).await.asked.map(|asked| asked.relays), Some(0));
    assert!(
        rig.notifications()
            .iter()
            .all(|text| !text.contains("no question was put to you")),
        "{:?}",
        rig.notifications()
    );
    assert_eq!(phase(&rig).kind(), PhaseKind::InProgress);
}

#[tokio::test]
async fn a_checks_answer_saved_by_the_human_during_a_lead_run_that_ends_done_is_taken() {
    let mut rig = checking_rig("script:edit-test,checks-lead-holds-done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;
    let file = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    let asked = std::fs::read_to_string(&file).unwrap();
    let answered = format!(
        "{}\n**ANSWERED**\n",
        asked.replace("**Verdict:**", "**Verdict:** allow")
    );
    std::fs::write(&file, answered).unwrap();
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();

    reviews_asked(&rig).await;
    let third_prompt = rig.prompt(&tasks[0], 3).await;
    rig.stop().await.unwrap();

    assert!(
        third_prompt.contains("THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS"),
        "{third_prompt}"
    );
    let logs = agent_runtime::history::Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    assert!(
        logs.iter()
            .all(|row| row.event() != agent_core::log::LogEvent::QuestionsSelfAnswered),
        "{logs:?}"
    );
}

/// Installs a nextest boundary fake without changing any existing CLI behavior.
fn census_fixture(rig: &Rig, mode: &str, inventory: &str, ran: usize) {
    use std::os::unix::fs::PermissionsExt;
    let bin = rig.home.root().join("census-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, format!("#!/bin/sh\nset -eu\n{inventory}\n")).unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let config = config
        .replace("[verify]", &format!("[verify]\ncensus = \"{mode}\""))
        .replace(
            "[binaries]",
            &format!(
                "[binaries]\nagent_path = [\"{}\", \"/usr/bin\", \"/bin\"]",
                bin.display()
            ),
        )
        .replace(
            "test ! -e gate-fails",
            &format!("echo 'Summary [0.1s] {ran} tests run: {ran} passed, 0 skipped'"),
        );
    std::fs::write(rig.home.config_file(), config).unwrap();
}

#[tokio::test]
async fn census_mismatch_returns_the_counts_to_the_round_and_off_publishes() {
    for mode in ["nextest", "off"] {
        let mut rig = Rig::new(
            &[
                normal("claude-1", "commit-clean,sleep"),
                investigator("inv-r1", APPROVE),
                investigator("inv-r2", APPROVE),
            ],
            5,
            false,
        )
        .await;
        census_fixture(
            &rig,
            mode,
            r#"echo '{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false},"b":{"ignored":false}}}}}'"#,
            1,
        );
        rig.start().await;
        let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
        if mode == "nextest" {
            rig.wait_for("the second run to retain its census prompt", || {
                rig.repo
                    .join(".git/fake-records")
                    .join(tasks[0].as_str())
                    .join(".fake-prompt-2")
                    .exists()
            })
            .await;
            let prompt = rig.kept_prompt(&tasks[0], 2);
            rig.stop().await.unwrap();
            assert!(prompt.contains("THE GATE DID NOT RUN EVERY TEST"), "{prompt}");
            assert!(prompt.contains("lists 2 tests"), "{prompt}");
            assert!(prompt.contains("ran 1 of them"), "{prompt}");
            assert!(prompt.contains("gate-2.log"), "{prompt}");
            assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")), []);
        } else {
            rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
                .await;
            rig.stop().await.unwrap();
            assert_eq!(rig.kept_runs(&tasks[0]), 1);
        }
    }
}

// ---- the tests of the base that the tip lost ----------------------------------------------------------------------------

/// The listing of the fake `cargo nextest list`: the tests `a` and `b` while `names.txt` lists `b`, `a` alone once it does not.
const LISTING_WITH_B: &str = r#"if grep -qx b names.txt; then echo '{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false},"b":{"ignored":false}}}}}'; else echo '{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false}}}}}'; fi"#;

/// A rig whose base lists the tests `a` and `b` in `names.txt`, with the census `census` and the lead `lead`; the lead's
/// `remove-name` script takes `b` out of the list.
async fn removed_test_rig(lead: &'static str, census: &str) -> Rig {
    let rig = checking_rig(lead, 2, SILENT, SILENT).await;
    std::fs::write(rig.repo.join("names.txt"), "a\nb\n").unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "List the tests a and b"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    script(
        &rig,
        "remove-name",
        "printf 'a\\n' > names.txt\ngit add names.txt\ncommit -m 'Remove the test b from the list'\n",
    );
    census_fixture(&rig, census, LISTING_WITH_B, 1);
    rig
}

#[tokio::test]
async fn a_test_of_the_base_the_tip_lost_is_asked_of_the_human_by_name_and_starts_no_review_until_they_allow_it() {
    let mut rig = removed_test_rig("script:remove-name,questions,done", "nextest").await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;

    // Held: the pull request is a draft and no review is asked.
    assert_eq!(phase(&rig).kind(), PhaseKind::InProgress);
    assert_eq!(rig.state().team(&team).unwrap().reviewers(), []);
    assert!(rig.github.pulls()[0].draft);
    // The question names the removed test.
    let file = questions_of(&rig, &tasks[0], 1);
    assert_eq!(file.entries().len(), 1);
    assert!(
        file.entries()[0].title().contains("\"fixture\"::\"b\""),
        "{}",
        file.entries()[0].title()
    );

    answer(&rig, &tasks[0], 1, "allow").await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(
        kept.allowed_of(&["1.1".parse().unwrap()]),
        [Subject::RemovedTest {
            name: "\"fixture\"::\"b\"".to_owned()
        }]
    );
}

#[tokio::test]
async fn with_the_census_off_a_removed_test_is_not_judged_and_the_round_goes_to_review() {
    let mut rig = removed_test_rig("script:remove-name,done", "off").await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.home.questions_file(&tasks[0], NonZeroU32::MIN).exists());
    assert!(!rig.github.pulls()[0].draft);
}

#[tokio::test]
async fn a_census_listing_holds_publication_but_keeps_the_owner_socket_responsive() {
    let mut rig = removed_test_rig("script:remove-name,done", "nextest").await;
    let marker = rig.home.root().join("listing-started");
    let release = rig.home.root().join("listing-release");
    let made = std::process::Command::new("mkfifo").arg(&release).status().unwrap();
    assert!(made.success());
    let cargo = rig.home.root().join("census-bin/cargo");
    let original = std::fs::read_to_string(&cargo).unwrap();
    std::fs::write(
        &cargo,
        format!(
            "#!/bin/sh\nset -eu\nif grep -qx b names.txt; then\n: > '{}'\nread release < '{}'\nfi\n{}",
            marker.display(),
            release.display(),
            original
        ),
    )
    .unwrap();
    rig.start().await;
    let (_, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the blocked base listing", || marker.exists()).await;
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(
                Client::Cli,
                Command::Status(agent_core::protocol::StatusRequest { target: None }),
            )
            .await
    })
    .await;
    assert!(rig.github.pulls()[0].draft);
    // Release the boundary fake even when the owner could not answer, so failure leaves no blocked child.
    std::fs::write(&release, "continue\n").unwrap();
    rig.stop().await.unwrap();
    assert!(
        matches!(response, Ok(Ok(Reply::Teams { .. }))),
        "a pending census must answer status: {response:?}"
    );
}

#[tokio::test]
async fn a_failed_base_census_keeps_the_round_draft_and_records_a_publication_failure() {
    let mut rig = removed_test_rig("script:remove-name,done", "nextest").await;
    let cargo = rig.home.root().join("census-bin/cargo");
    let original = std::fs::read_to_string(&cargo).unwrap();
    std::fs::write(
        &cargo,
        format!("#!/bin/sh\nset -eu\nif grep -qx b names.txt; then exit 1; fi\n{original}"),
    )
    .unwrap();
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the failed base listing to be recorded", |state| {
            state
                .team(&team)
                .unwrap()
                .items()
                .iter()
                .any(|item| item.publish_tries() > 0)
        })
        .await;
    rig.stop().await.unwrap();

    assert_eq!(state.team(&team).unwrap().reviewers(), []);
    assert!(rig.github.pulls()[0].draft);
    assert_eq!(state.team(&team).unwrap().items()[0].publish_tries(), 1);
}

#[tokio::test]
async fn question_evidence_created_for_supervisor_can_authorize_an_allowance() {
    use agent_core::state::{ChecksQuestionIssue, ChecksQuestionKind, SubjectDecidedBy};

    let mut rig = checking_rig("script:edit-test", 2, SILENT, SILENT).await;
    let config = tokio::fs::read_to_string(rig.home.config_file()).await.unwrap();
    let checks =
        "[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n";
    assert!(config.contains(checks));
    tokio::fs::write(rig.home.config_file(), config.replace(checks, ""))
        .await
        .unwrap();
    scripts(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();
    tokio::fs::write(
        rig.home.config_file(),
        format!(
            "{config}\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"codex\"\nchecks = \"test_changes\"\npermissions = [\"answer\"]\n"
        ),
    )
    .await
    .unwrap();
    let Stepped {
        mut owner,
        writer,
        _notices: mut notices,
        _events,
    } = generated_supervisor_question(&rig, &team, &tasks[0]).await;

    let subject = Subject::Path("tests/existing.txt".parse().unwrap());
    let before = record(&rig, &tasks[0]).await;
    assert_eq!(before.asked.as_ref().unwrap().subjects, vec![subject.clone()]);
    assert_eq!(
        before.question_issues,
        vec![ChecksQuestionIssue {
            subject: subject.clone(),
            kind: ChecksQuestionKind::TestChanged
        }]
    );
    let decider = DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    };
    let (reply, split) = owner
        .answer_request(&Client::Cli, allow_answer(&tasks[0]), decider.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![tasks[0].clone()],
            entry: None,
        }
    );
    assert_eq!(split, None);
    let after = record(&rig, &tasks[0]).await;
    let item = after.items.get(&"1.1".parse().unwrap()).unwrap();
    assert_eq!(item.allowed, [subject.clone()].into_iter().collect());
    assert_eq!(item.allowed_by, vec![SubjectDecidedBy { subject, by: decider }]);
    let notice = notices.try_recv().unwrap();
    assert!(
        notice
            .notification
            .title()
            .contains("Supervisor alpha allowed `tests/existing.txt`")
    );
    assert!(notice.notification.body().contains("checks = \"test_changes\""));
    assert_eq!(
        notices.try_recv().unwrap_err(),
        tokio::sync::mpsc::error::TryRecvError::Empty
    );
    drop(owner);
    crate::daemon::history::close(writer).await;
}

#[tokio::test]
async fn question_evidence_is_omitted_when_no_supervisor_is_configured() {
    let mut rig = checking_rig("script:edit-test,questions,done", 2, SILENT, SILENT).await;
    scripts(&rig);
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();

    let kept = record(&rig, &tasks[0]).await;
    assert_eq!(
        kept.asked.as_ref().unwrap().subjects,
        vec![Subject::Path("tests/existing.txt".parse().unwrap())]
    );
    assert_eq!(kept.question_issues, Vec::new());
    let bytes = tokio::fs::read(rig.home.checks_file(&tasks[0])).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json.get("question_issues"), None);
}

/// Creates a real checks question without launching a sandboxed stand-in from the unit-test binary.
async fn generated_supervisor_question(rig: &Rig, team: &agent_core::ids::TeamId, task: &TaskId) -> Stepped {
    use agent_core::config::AbsolutePath;
    use agent_runtime::git::{CommitIdentity, Git};

    use crate::daemon::owner::rounds::checks::{Held, Reviewing};
    use crate::daemon::owner::rounds::publish::{Ready, Site};

    let mut stepped = stepped(rig).await;
    let owner = &mut stepped.owner;
    let lead = owner.lead_of(team).unwrap();
    let tree = rig.worktree(task);
    let identity = CommitIdentity::new("Fixture Author".to_owned(), "fixture@example.com".to_owned(), None);
    let record = owner.parts.store.load_gate_record(task).await.unwrap().unwrap();
    let ready = Ready {
        git: Git::new(AbsolutePath::from_str(tree.to_str().unwrap()).unwrap(), identity),
        tip: record.result.head.clone(),
        record,
    };
    let remote = rig.github.pulls().into_iter().next().unwrap();
    let branch = remote.head.parse().unwrap();
    let items = ["1.1".parse().unwrap()];
    let pulls = owner.pulls.clone().unwrap();
    let site = Site {
        pulls: &pulls,
        team,
        lead: &lead,
    };
    let reviewing = Reviewing {
        items: &items,
        ready: &ready,
        branch: &branch,
        pr: agent_core::state::PrNumber::new(NonZeroU32::new(remote.number).unwrap()),
        description: &remote.body,
    };
    let now = "2026-12-07T10:00:00Z".parse().unwrap();
    assert_eq!(
        owner.check_before_review(site, &reviewing, now).await.unwrap(),
        Some(Held::WakeLead)
    );
    let located = owner.locate(task).unwrap();
    let origin = owner.questions_origin(task).await.unwrap();
    assert!(matches!(
        owner.ask(task, &located, now, &mut Vec::new(), origin).await.unwrap(),
        crate::daemon::owner::Asked::Recorded(_)
    ));
    let mut wire: serde_json::Value = serde_json::from_str(&owner.parts.state.to_json().unwrap()).unwrap();
    wire["teams"][0]["crew"]["member"]["status"] = serde_json::json!("questions");
    owner.parts.state = agent_core::state::State::from_json(&wire.to_string()).unwrap();
    stepped
}

/// The wait line `show` gives for the round `round` while it is idle, once the round has one.
async fn shown_wait_of(rig: &Rig, round: &agent_core::ids::RoundId) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(
                Client::Cli,
                Command::Show(agent_core::protocol::ShowRequest {
                    target: agent_core::protocol::Target::Round(round.clone()),
                }),
            )
            .await
            .unwrap();
        let Reply::Round { round: detail } = reply else {
            panic!("expected round detail: {reply:?}");
        };
        if let Some(waiting) = detail.waiting.filter(|line| line.contains(", owed by ")) {
            return waiting;
        }
        assert!(std::time::Instant::now() < deadline, "the round never showed a wait");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_round_whose_census_runs_is_owed_by_the_harness_not_the_human() {
    let mut rig = removed_test_rig("script:remove-name,done", "nextest").await;
    let marker = rig.home.root().join("listing-started");
    let release = rig.home.root().join("listing-release");
    let made = std::process::Command::new("mkfifo").arg(&release).status().unwrap();
    assert!(made.success());
    let cargo = rig.home.root().join("census-bin/cargo");
    let original = std::fs::read_to_string(&cargo).unwrap();
    std::fs::write(
        &cargo,
        format!(
            "#!/bin/sh\nset -eu\nif grep -qx b names.txt; then\n: > '{}'\nread release < '{}'\nfi\n{}",
            marker.display(),
            release.display(),
            original
        ),
    )
    .unwrap();
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the blocked base listing", || marker.exists()).await;
    let round = rig.state().team(&team).unwrap().rounds().last().unwrap().id().clone();
    let waiting = tokio::time::timeout(std::time::Duration::from_secs(90), shown_wait_of(&rig, &round)).await;
    // Release the boundary fake whatever the wait was, so a failure leaves no blocked child.
    std::fs::write(&release, "continue\n").unwrap();
    rig.stop().await.unwrap();

    let waiting = waiting.expect("the round never showed a wait in time");
    assert!(
        waiting.starts_with("a gate of the harness, owed by the harness since "),
        "{waiting}"
    );
}
