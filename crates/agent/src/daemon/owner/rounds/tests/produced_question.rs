//! Post-merge produced task list question lifecycle: recording after harness or external merges, rendering details and
//! recommended agents, unreadable-answer handling, holding the producing team open, restart recovery, and broken lists.

use std::num::NonZeroU32;
use std::process::Command;

use agent_core::ids::{AgentName, TaskId};
use agent_core::protocol::{
    AnswerInput, AnswerList, AnswerRequest, Client, Command as ProtocolCommand, Reply, StatusRequest,
};
use agent_core::questions::Verdict;
use agent_core::state::{
    BrokenProducedListState, ItemPhase, MergeMode, ProducedListOutcome, ProducedListQuestion,
    ProducedListQuestionState, State,
};
use agent_core::status::TaskStatus;

use super::rig::{Rig, investigator, normal};
use crate::client::Connection;

/// Fake-CLI scenario for a reviewer that approves every pull request.
const APPROVE: &str = "done:VERDICT: APPROVE\\nSUMMARY: fine";

/// A single-item task list whose item 1.1 produces `tasks/follow-up.md`.
const PRODUCES_LIST: &str = "\
Research the merge queue and write its follow-up task list.

1. Research
[ ] 1.1 Write the follow-up task list
    Produces: task-list tasks/follow-up.md
";

/// A member script that commits a valid `tasks/follow-up.md` with two features and three items.
const SCRIPT_GOOD: &str = "\
mkdir -p tasks
cat <<'EOF' > tasks/follow-up.md
Short description: Follow-up work for the merge queue.

Follow-up brief for the merge queue.

1. Queue fixes
[ ] 1.1 Stabilize merge retries
[ ] 1.2 Add merge metrics

2. Docs
[ ] 2.1 Document queue recovery
EOF
git add tasks/follow-up.md
commit -m 'Write valid produced task list'
";

/// Builds a per-item rig with coordinator `inv-lead`, member `claude-1`, and two reviewers.
async fn produced_question_rig(reviewer_scenario: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:good,done:First,sleep"),
            investigator("inv-r1", reviewer_scenario),
            investigator("inv-r2", reviewer_scenario),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();

    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("good.sh"),
        format!(
            "set -eu\ncommit() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }}\n{SCRIPT_GOOD}"
        ),
    )
    .unwrap();
    rig
}

/// Sends a status request so the daemon finishes its current look or restart recovery, and returns the state.
async fn status_tick(rig: &Rig) -> State {
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, ProtocolCommand::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    rig.state()
}

/// Waits for three status round-trips so the daemon has looked at its teams again.
async fn looked_again(rig: &Rig) {
    for _ in 0..3 {
        status_tick(rig).await;
    }
}

/// Waits until produced-list question `number` of `lead` is written and open (or `lead` closes without asking), and
/// returns the question file text.
async fn wait_for_produced_question(rig: &Rig, lead: &TaskId, number: u32) -> String {
    let path = rig.home.questions_file(lead, NonZeroU32::new(number).unwrap());
    rig.wait_for(
        &format!("produced-list question {number} of {lead} or lead done"),
        || {
            let asked = path.exists()
                && rig.state().find_task(lead).is_some_and(|found| {
                    found.member.status() == TaskStatus::Questions
                        && found
                            .member
                            .open_question()
                            .is_some_and(|question| question.number().get() == number)
                });
            let done = rig
                .state()
                .find_task(lead)
                .is_some_and(|found| found.member.status() == TaskStatus::Done);
            asked || done
        },
    )
    .await;
    assert!(
        path.exists(),
        "expected produced-list question {number} for lead {lead}, but lead closed without asking"
    );
    assert_eq!(
        rig.state().find_task(lead).map(|found| found.member.status()),
        Some(TaskStatus::Questions),
        "lead {lead} must wait in Questions status for produced-list question {number}"
    );
    std::fs::read_to_string(&path).unwrap()
}

/// Sends answer `text` for question `number` of `task` through the daemon socket and returns the result.
async fn send_answer(rig: &Rig, task: &TaskId, number: u32, text: &str) -> Result<Reply, crate::client::ClientError> {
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
            ProtocolCommand::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
}

/// Sends answer `text` for question `number` of `task` and asserts it was applied.
async fn answer_produced(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let reply = send_answer(rig, task, number, text).await.unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// Reads the `produced-lists.json` sidecar of `lead`.
fn read_sidecar(rig: &Rig, lead: &TaskId) -> Vec<ProducedListQuestion> {
    let path = rig.home.produced_list_file(lead);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_slice(&bytes).unwrap()
}

/// Runs a git command in `dir` and asserts success.
fn run_git(dir: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn a_merged_item_that_produces_a_list_asks_the_human() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "item 1.1 merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    let text = wait_for_produced_question(&rig, &lead, 1).await;
    let sidecar = read_sidecar(&rig, &lead);
    assert_eq!(sidecar.len(), 1);
    assert_eq!(sidecar[0].item.to_string(), "1.1");
    assert_eq!(sidecar[0].pr.get().get(), 1);
    assert_eq!(sidecar[0].path.as_str(), "tasks/follow-up.md");
    assert!(
        matches!(
            &sidecar[0].outcome,
            ProducedListOutcome::Valid {
                state: ProducedListQuestionState::Waiting,
                ..
            }
        ),
        "{:?}",
        sidecar[0].outcome
    );
    assert!(text.contains("Item 1.1 (pull request 1)"), "{text}");

    answer_produced(&rig, &lead, 1, "run: claude-1 inv-lead").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert_eq!(settled.len(), 1);
    let expected: Vec<AgentName> = ["claude-1", "inv-lead"]
        .into_iter()
        .map(|name| name.parse().unwrap())
        .collect();
    match &settled[0].outcome {
        ProducedListOutcome::Valid {
            state: ProducedListQuestionState::Start { agents },
            ..
        } => assert_eq!(agents.as_slice(), expected.as_slice()),
        other => panic!("expected Start with chosen agents, got {other:?}"),
    }
}

#[tokio::test]
async fn the_question_lists_items_and_recommended_agents() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "item 1.1 merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    let text = wait_for_produced_question(&rig, &lead, 1).await;

    assert!(text.contains(&format!("# Questions — {lead}")), "{text}");
    assert!(
        text.contains(&format!(
            "Item 1.1 (pull request 1) of team {team} produced task list `tasks/follow-up.md`"
        )),
        "{text}"
    );
    assert!(text.contains("Follow-up work for the merge queue."), "{text}");
    assert!(text.contains("Queue fixes"), "{text}");
    assert!(text.contains("1.1 Stabilize merge retries"), "{text}");
    assert!(text.contains("1.2 Add merge metrics"), "{text}");
    assert!(text.contains("Docs"), "{text}");
    assert!(text.contains("2.1 Document queue recovery"), "{text}");
    assert!(
        text.contains("a) Start it with the recommended agents (inv-lead claude-1)."),
        "{text}"
    );
    assert!(text.contains("run: <agent>"), "{text}");
    assert!(
        text.contains("b) Do not start it; the list stays in the repository."),
        "{text}"
    );

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    let expected: Vec<AgentName> = ["inv-lead", "claude-1"]
        .into_iter()
        .map(|name| name.parse().unwrap())
        .collect();
    match &settled[0].outcome {
        ProducedListOutcome::Valid {
            state: ProducedListQuestionState::Start { agents },
            ..
        } => assert_eq!(agents.as_slice(), expected.as_slice()),
        other => panic!("expected Start with recommended agents, got {other:?}"),
    }
}

#[tokio::test]
async fn an_unreadable_answer_is_answered_back_once() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "item 1.1 merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    let text = wait_for_produced_question(&rig, &lead, 1).await;
    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    let notices_before = rig.notifications().len();

    let unreadable = text.replace("**Verdict:**", "**Verdict:** maybe\n\n**ANSWERED**\n");
    std::fs::write(&path, &unreadable).unwrap();
    rig.wait_for("unreadable answer notice", || {
        rig.notifications().len() > notices_before
    })
    .await;
    let notices_after_first = rig.notifications().len();
    assert_eq!(
        notices_after_first,
        notices_before + 1,
        "unreadable answer must notify once: {:?}",
        rig.notifications()
    );

    // Saving the same unreadable answer again must not notify a second time.
    std::fs::write(&path, &unreadable).unwrap();
    looked_again(&rig).await;
    assert_eq!(
        rig.notifications().len(),
        notices_after_first,
        "repeated unreadable answer must not notify again: {:?}",
        rig.notifications()
    );
    assert_eq!(
        rig.state().find_task(&lead).map(|found| found.member.status()),
        Some(TaskStatus::Questions)
    );

    // Answering validly with `b` dismisses the question and closes the team.
    answer_produced(&rig, &lead, 1, "b").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert!(
        matches!(
            settled[0].outcome,
            ProducedListOutcome::Valid {
                state: ProducedListQuestionState::Dismissed,
                ..
            }
        ),
        "{:?}",
        settled[0].outcome
    );
}

#[tokio::test]
async fn the_team_stays_open_while_the_question_is_open() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "item 1.1 merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    wait_for_produced_question(&rig, &lead, 1).await;

    // Several daemon looks pass while the question is open: the team must stay open.
    looked_again(&rig).await;
    let state = rig.state();
    assert_eq!(
        state.find_task(&lead).map(|found| found.member.status()),
        Some(TaskStatus::Questions),
        "producing team lead must stay in Questions while produced-list question is open"
    );

    answer_produced(&rig, &lead, 1, "b").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn the_question_survives_a_restart() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "item 1.1 merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    wait_for_produced_question(&rig, &lead, 1).await;
    assert_eq!(read_sidecar(&rig, &lead).len(), 1);
    rig.stop().await.unwrap();

    // Restart the daemon on the same AGENTS_HOME.
    rig.start().await;
    let recovered = status_tick(&rig).await;
    let found = recovered.find_task(&lead).expect("lead after restart");
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.open_question().map(|q| q.number().get()), Some(1));

    // Team still stays open across looks after restart.
    looked_again(&rig).await;
    assert_eq!(
        rig.state().find_task(&lead).map(|found| found.member.status()),
        Some(TaskStatus::Questions)
    );

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert!(
        matches!(
            settled[0].outcome,
            ProducedListOutcome::Valid {
                state: ProducedListQuestionState::Start { .. },
                ..
            }
        ),
        "{:?}",
        settled[0].outcome
    );
}

#[tokio::test]
async fn a_list_broken_at_the_merge_commit_offers_only_b() {
    let mut rig = produced_question_rig("sleep").await;
    rig.start().await;
    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();
    let member = tasks[1].clone();

    rig.item_where("1.1", "item 1.1 in review", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;

    // Push a commit onto the PR branch that breaks `tasks/follow-up.md`, then merge externally on GitHub.
    let branch = format!("agents/claude-1/{member}-1.1");
    let scratch = tempfile::tempdir().unwrap();
    run_git(
        scratch.path(),
        &["clone", "--branch", &branch, rig.origin.to_str().unwrap(), "checkout"],
    );
    let checkout = scratch.path().join("checkout");
    std::fs::write(
        checkout.join("tasks/follow-up.md"),
        "Broken list.\n\n## [ ] 1.1 Suspect heading item\n\n1. Next\n[ ] 1.1 Real item\n",
    )
    .unwrap();
    run_git(&checkout, &["add", "tasks/follow-up.md"]);
    run_git(
        &checkout,
        &[
            "-c",
            "user.name=Human",
            "-c",
            "user.email=human@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "Break produced list before external merge",
        ],
    );
    run_git(&checkout, &["push", "origin", &branch]);
    rig.github.merged_by_a_human(1);

    rig.item_where("1.1", "item 1.1 merged externally", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    let text = wait_for_produced_question(&rig, &lead, 1).await;

    assert!(
        !text.contains("a) Start it with the recommended agents"),
        "broken produced-list question must not offer `a`: {text}"
    );
    assert!(
        text.contains("b) Do not start it; the list stays in the repository."),
        "broken produced-list question must offer `b`: {text}"
    );
    assert!(
        text.contains("line 3"),
        "broken produced-list question must explain why the check failed: {text}"
    );

    let sidecar = read_sidecar(&rig, &lead);
    assert_eq!(sidecar.len(), 1);
    assert!(
        matches!(
            &sidecar[0].outcome,
            ProducedListOutcome::Broken {
                state: BrokenProducedListState::Waiting,
                ..
            }
        ),
        "{:?}",
        sidecar[0].outcome
    );

    // Answering `a` on a broken produced-list question is refused.
    let refused = send_answer(&rig, &lead, 1, "a").await;
    assert!(
        matches!(refused, Err(crate::client::ClientError::Refused { .. })),
        "answering `a` on a broken produced-list question must be refused, got {refused:?}"
    );

    // Answering `b` dismisses the broken question and closes the team.
    answer_produced(&rig, &lead, 1, "b").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert!(
        matches!(
            settled[0].outcome,
            ProducedListOutcome::Broken {
                state: BrokenProducedListState::Dismissed,
                ..
            }
        ),
        "{:?}",
        settled[0].outcome
    );
}

#[tokio::test]
async fn a_merge_without_commit_records_a_broken_question() {
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::config::AbsolutePath;
    use agent_core::ids::{BranchName, ItemId};
    use agent_core::state::{CommitId, MergeReceipt, PrNumber, PullRequest, Timestamp};
    use agent_runtime::agentbus::AgentBus;
    use agent_runtime::clock::{SharedClock, SystemClock};
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::prompts::PromptLoader;
    use agent_runtime::questions_prompts::QuestionsPrompts;
    use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
    use agent_runtime::settings::Settings;
    use agent_runtime::store::StateStore;
    use agent_runtime::team_prompts::TeamPrompts;
    use rand::{SeedableRng, rngs::StdRng};
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;

    use crate::daemon::owner::{Owner, OwnerParts};

    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (team_id, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    let lead = tasks[0].clone();
    rig.status_is(&lead, TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    let store = Arc::new(StateStore::open(rig.home.clone()).await.unwrap());
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language().clone();
    let texts = Arc::new(HarnessPrompts::load(&prompts, &language).await.unwrap());
    let clock = SharedClock::new(SystemClock);
    let engine = RunEngine::new(EngineParts {
        store: Arc::clone(&store),
        texts: Arc::clone(&texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(std::num::NonZeroUsize::new(4).unwrap()),
        clock: clock.clone(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(1),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: AbsolutePath::from_str("/opt/bin").unwrap(),
    });
    let (notices, _deliveries) = mpsc::channel(16);
    let (events, _kept) = broadcast::channel(16);
    let parts = OwnerParts {
        state: store.load().await.unwrap(),
        team_texts: Arc::new(TeamPrompts::load(&prompts, &language).await.unwrap()),
        question_texts: Arc::new(QuestionsPrompts::load(&prompts, &language).await.unwrap()),
        rules: Arc::new(PromptLoader::load(&prompts, &language).await.unwrap()),
        bus: AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            rig.home.absolute_root().clone(),
        ),
        opens: None,
        engine,
        clock: clock.clone(),
        rng: StdRng::seed_from_u64(1),
        notices,
        events,
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        tick: Duration::from_millis(20),
        store,
        settings: Arc::clone(&settings),
        texts,
        notifier: agent_runtime::notify::Notifier::from_config(
            settings.config.notifications(),
            &rig.home,
            &settings.secrets,
        ),
        free_space: agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(
            200 * 1024 * 1024 * 1024,
        )),
    };
    let mut owner = Owner::new(parts, CancellationToken::new());

    let item: ItemId = "1.1".parse().unwrap();
    let pr = PrNumber::new(NonZeroU32::new(7).unwrap());
    let head = CommitId::try_from("a".repeat(40)).unwrap();
    let receipt = MergeReceipt {
        pr: PullRequest {
            number: pr,
            branch: BranchName::try_from("agents/claude-1/task-1-1.1".to_owned()).unwrap(),
            opened_at: Timestamp::now(&clock).unwrap(),
        },
        head,
        commit: None,
    };
    owner
        .record_produced_list_questions(&team_id, pr, &[item], Some(&receipt))
        .await
        .unwrap();

    let sidecar = read_sidecar(&rig, &lead);
    assert_eq!(
        sidecar.len(),
        1,
        "a merge receipt without a commit must record a broken produced-list question"
    );
    assert!(
        matches!(
            &sidecar[0].outcome,
            ProducedListOutcome::Broken {
                state: BrokenProducedListState::Waiting,
                error,
            } if error.contains("commit")
        ),
        "{:?}",
        sidecar[0].outcome
    );
    let text = std::fs::read_to_string(rig.home.questions_file(&lead, NonZeroU32::MIN)).unwrap();
    assert!(!text.contains("a) Start it with the recommended agents"), "{text}");
    assert!(
        text.contains("b) Do not start it; the list stays in the repository."),
        "{text}"
    );
}
