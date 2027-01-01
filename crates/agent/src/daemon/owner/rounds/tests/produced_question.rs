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
    ProducedListQuestionState, ProducedListStart, State,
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
    assert_eq!(
        sidecar[0].path.as_ref().map(agent_core::repo_path::RepoPath::as_str),
        Some("tasks/follow-up.md")
    );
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
    use agent_core::ids::{BranchName, ItemId};
    use agent_core::state::{CommitId, MergeReceipt, PrNumber, PullRequest, Timestamp};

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

    let (mut owner, clock) = owner_for_rig(&rig).await;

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

/// Builds an in-process [`crate::daemon::owner::Owner`] backed by `rig.home`.
async fn owner_for_rig(rig: &Rig) -> (crate::daemon::owner::Owner, agent_runtime::clock::SharedClock) {
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::config::AbsolutePath;
    use agent_runtime::agentbus::AgentBus;
    use agent_runtime::clock::{SharedClock, SystemClock};
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::prompts::PromptLoader;
    use agent_runtime::questions_prompts::QuestionsPrompts;
    use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
    use agent_runtime::settings::Settings;
    use agent_runtime::team_prompts::TeamPrompts;
    use rand::{SeedableRng, rngs::StdRng};
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;

    use crate::daemon::owner::{Owner, OwnerParts};

    let store = super::rig::open_store(rig).await;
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
    (Owner::new(parts, CancellationToken::new()), clock)
}

/// Builds a valid [`ProducedListQuestion`] for `team` with `state`.
fn sample_produced_question(team: &agent_core::ids::TeamId, state: ProducedListQuestionState) -> ProducedListQuestion {
    use agent_core::ids::ItemId;
    use agent_core::protocol::AgentList;
    use agent_core::repo_path::RepoPath;
    use agent_core::state::{CommitId, PrNumber};

    let agents = AgentList::try_from(vec![
        "inv-lead".parse::<AgentName>().unwrap(),
        "claude-1".parse::<AgentName>().unwrap(),
    ])
    .unwrap();
    ProducedListQuestion {
        number: NonZeroU32::MIN,
        team: team.clone(),
        item: "1.1".parse::<ItemId>().unwrap(),
        pr: PrNumber::new(NonZeroU32::MIN),
        commit: Some(CommitId::try_from("b".repeat(40)).unwrap()),
        path: Some(RepoPath::try_from("tasks/follow-up.md".to_owned()).unwrap()),
        outcome: ProducedListOutcome::Valid {
            text: "Short description: Follow-up.\n\n1. Fix\n[ ] 1.1 Do it\n".to_owned(),
            recommended: agents,
            state,
        },
        start: ProducedListStart::Idle,
        refusal: None,
    }
}

#[tokio::test]
async fn the_team_stays_open_when_a_produced_list_question_is_deferred() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (team_id, tasks) = rig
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
    drop(wait_for_produced_question(&rig, &lead, 1).await);
    rig.stop().await.unwrap();

    let (mut owner, _clock) = owner_for_rig(&rig).await;
    // Move the lead out of Questions (to Waiting) while all items are Done, so only the deferred produced-list
    // question holds the team open.
    {
        let mut member = owner.parts.state.find_task_mut(&lead).unwrap().1;
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let deferred = sample_produced_question(&team_id, ProducedListQuestionState::Deferred);
    owner.watch.produced_list_questions.insert(lead.clone(), vec![deferred]);

    let mut look = crate::daemon::owner::teams::Look::default();
    owner.close_if_finished(&team_id, &mut look).await.unwrap();
    assert!(
        !owner.closed.contains(&team_id),
        "team must not close while a deferred produced-list question is open"
    );
    assert_eq!(
        owner.parts.state.find_task(&lead).unwrap().member.status(),
        TaskStatus::Waiting
    );

    owner.watch.produced_list_questions.remove(&lead);
    owner.close_if_finished(&team_id, &mut look).await.unwrap();
    assert!(
        owner.closed.contains(&team_id),
        "team must close once no produced-list question remains open"
    );
}

#[tokio::test]
async fn a_produced_list_answer_is_not_sent_to_a_running_lead() {
    use crate::daemon::questions::watch::Saved;

    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (_team_id, tasks) = rig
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

    let (mut owner, _clock) = owner_for_rig(&rig).await;
    {
        let mut member = owner.parts.state.find_task_mut(&lead).unwrap().1;
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }

    let q_path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    std::fs::create_dir_all(q_path.parent().unwrap()).unwrap();
    let answered = format!(
        "# Questions — {lead}\n\n\
         ## 1. Item 1.1 (pull request 1) of team team-1 produced task list `tasks/follow-up.md`: start it as a new team?\n\
         Follow-up list.\n\n\
         a) Start it with the recommended agents (inv-lead claude-1).\n\
         run: <agent> ... — Start it with these agents instead.\n\
         b) Do not start it; the list stays in the repository.\n\n\
         **Recommended:** a) — start it.\n\n\
         **Verdict:** a\n\n\
         **ANSWERED**\n"
    );
    std::fs::write(&q_path, answered).unwrap();

    owner
        .adopt_saved_file(Saved {
            task: lead.clone(),
            number: NonZeroU32::MIN,
        })
        .await
        .unwrap();
    assert!(
        !owner.sent_while_running.sent.contains(&(lead.clone(), NonZeroU32::MIN)),
        "a produced-list answer must never be sent to a running lead on the bus"
    );
}

#[tokio::test]
async fn recovery_reasks_a_waiting_question_never_recorded_in_state() {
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

    let (mut owner, _clock) = owner_for_rig(&rig).await;
    let waiting = sample_produced_question(&team_id, ProducedListQuestionState::Waiting);
    owner
        .parts
        .store
        .save_produced_list_questions(&lead, &[waiting])
        .await
        .unwrap();

    owner.recover_produced_list_questions().await.unwrap();
    assert!(
        rig.home.questions_file(&lead, NonZeroU32::MIN).exists(),
        "unrecorded waiting question must be deferred and asked again on recovery"
    );
    assert_eq!(
        owner.parts.state.find_task(&lead).unwrap().member.status(),
        TaskStatus::Questions
    );
    assert_eq!(
        owner
            .parts
            .state
            .find_task(&lead)
            .unwrap()
            .member
            .open_question()
            .map(agent_core::state::Question::number),
        Some(NonZeroU32::MIN)
    );
}

#[tokio::test]
async fn recovery_settles_a_question_answered_while_the_daemon_was_down() {
    use agent_core::config::AbsolutePath;
    use agent_core::state::{AnsweredVia, Question, Timestamp};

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

    let (mut owner, clock) = owner_for_rig(&rig).await;
    let now = Timestamp::now(&clock).unwrap();
    let q_path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    std::fs::create_dir_all(q_path.parent().unwrap()).unwrap();
    let answered = format!(
        "# Questions — {lead}\n\n\
         ## 1. Item 1.1 (pull request 1) of team {team_id} produced task list `tasks/follow-up.md`: start it as a new team?\n\
         Follow-up list.\n\n\
         a) Start it with the recommended agents (inv-lead claude-1).\n\
         run: <agent> ... — Start it with these agents instead.\n\
         b) Do not start it; the list stays in the repository.\n\n\
         **Recommended:** a) — start it.\n\n\
         **Verdict:** a\n\n\
         **ANSWERED**\n"
    );
    std::fs::write(&q_path, answered).unwrap();

    let mut member = owner.parts.state.find_task_mut(&lead).unwrap().1;
    let abs = AbsolutePath::try_from(q_path.to_string_lossy().into_owned()).unwrap();
    member.ask_question(Question::new(NonZeroU32::MIN, abs, now)).unwrap();
    member
        .answer_question(NonZeroU32::MIN, now, AnsweredVia::SavedFile, None)
        .unwrap();

    let waiting = sample_produced_question(&team_id, ProducedListQuestionState::Waiting);
    owner
        .parts
        .store
        .save_produced_list_questions(&lead, &[waiting])
        .await
        .unwrap();

    owner.recover_produced_list_questions().await.unwrap();
    let settled = read_sidecar(&rig, &lead);
    assert_eq!(settled.len(), 1);
    assert!(
        matches!(
            &settled[0].outcome,
            ProducedListOutcome::Valid {
                state: ProducedListQuestionState::Start { agents },
                ..
            } if agents.as_slice().len() == 2
        ),
        "question answered while the daemon was down must settle on recovery, got {:?}",
        settled[0].outcome
    );
}

/// Records an active run of `team_id` editing `q_path` at `at` in `rig`'s history database.
fn record_self_answer_edit(
    rig: &Rig,
    team_id: agent_core::ids::TeamId,
    lead: &TaskId,
    at: agent_core::state::Timestamp,
    q_path: &std::path::Path,
) {
    use std::sync::Arc;

    use agent_core::cli::ActivityEvent;
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
    use agent_core::ids::RunId;
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup};

    #[derive(Debug)]
    struct Reporter;
    impl agent_runtime::history::Reporter for Reporter {
        fn report(&self, problem: &agent_runtime::history::Problem) {
            panic!("unexpected history failure: {problem:?}");
        }
    }

    let run_id: RunId = "run-20270101-050000-self".parse().unwrap();
    let started = History::start(
        HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(Reporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    started.history.record(Record::Run(Box::new(RunStart {
        run: run_id.clone(),
        team: team_id,
        task: lead.clone(),
        at,
        agent: AgentIdentity {
            name: "inv-lead".to_owned(),
            tier: Tier::Investigator,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Coordinator,
        rounds: Vec::new(),
        why: RunWhy::Item {
            item: "1.1".parse().unwrap(),
        },
        prompt: "Answer it.".to_owned(),
        worktree: "/work/tree".parse().unwrap(),
        branch: "agents/inv-lead/self".parse().unwrap(),
        session: None,
    })));
    started.history.step(
        &run_id,
        at,
        ActivityEvent::FileEdit {
            path: q_path.to_string_lossy().into_owned(),
        },
    );
    drop(started.history);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_runs_own_answer_to_a_produced_list_question_is_refused() {
    let mut rig = produced_question_rig(APPROVE).await;
    rig.start().await;
    let (team_id, tasks) = rig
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
    let asked_at = rig
        .state()
        .find_task(&lead)
        .unwrap()
        .member
        .open_question()
        .unwrap()
        .asked_at();
    rig.stop().await.unwrap();
    let q_path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    let asked_copy = q_path.with_file_name("questions-1.asked.md");
    assert!(asked_copy.exists(), "QuestionOrigin::Harness must keep an asked copy");

    record_self_answer_edit(&rig, team_id, &lead, asked_at, &q_path);

    let self_answered = text.replace("**Verdict:**", "**Verdict:** a\n\n**ANSWERED**\n");
    std::fs::write(&q_path, self_answered).unwrap();

    let (mut owner, _clock) = owner_for_rig(&rig).await;
    owner
        .adopt_saved_file(crate::daemon::questions::watch::Saved {
            task: lead.clone(),
            number: NonZeroU32::MIN,
        })
        .await
        .unwrap();

    assert_eq!(
        owner.parts.state.find_task(&lead).unwrap().member.status(),
        TaskStatus::Questions,
        "a run's own answer must be refused and leave the lead in Questions"
    );
    let restored = std::fs::read_to_string(&q_path).unwrap();
    assert_eq!(restored, std::fs::read_to_string(&asked_copy).unwrap());
    let sidecar = read_sidecar(&rig, &lead);
    assert!(
        matches!(
            &sidecar[0].outcome,
            ProducedListOutcome::Valid {
                state: ProducedListQuestionState::Waiting,
                ..
            }
        ),
        "sidecar must stay Waiting after refused self_answer: {:?}",
        sidecar[0].outcome
    );
}

#[tokio::test]
async fn an_invalid_produces_declaration_records_a_broken_question() {
    use agent_core::ids::{BranchName, ItemId};
    use agent_core::state::{CommitId, MergeReceipt, PrNumber, PullRequest, Timestamp};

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

    // Replace the stored task list's Produces: path with an invalid traversal path; TaskList::parse keeps it
    // leniently while TaskList::produced(id) rejects it at merge time.
    let saved = std::fs::read_to_string(rig.home.state_file()).unwrap();
    let corrupted = saved.replace(
        "Produces: task-list tasks/follow-up.md",
        "Produces: task-list ../escape.md",
    );
    assert_ne!(corrupted, saved, "stored state must contain the Produces: line");
    std::fs::write(rig.home.state_file(), corrupted).unwrap();

    let (mut owner, clock) = owner_for_rig(&rig).await;
    let item: ItemId = "1.1".parse().unwrap();
    let pr = PrNumber::new(NonZeroU32::new(7).unwrap());
    let head = CommitId::try_from("a".repeat(40)).unwrap();
    let commit = CommitId::try_from("c".repeat(40)).unwrap();
    let receipt = MergeReceipt {
        pr: PullRequest {
            number: pr,
            branch: BranchName::try_from("agents/claude-1/task-1-1.1".to_owned()).unwrap(),
            opened_at: Timestamp::now(&clock).unwrap(),
        },
        head,
        commit: Some(commit.clone()),
    };
    owner
        .record_produced_list_questions(&team_id, pr, &[item], Some(&receipt))
        .await
        .unwrap();

    let sidecar = read_sidecar(&rig, &lead);
    assert_eq!(
        sidecar.len(),
        1,
        "an invalid Produces: declaration must record a broken produced-list question"
    );
    assert_eq!(sidecar[0].commit, Some(commit));
    assert_eq!(sidecar[0].path, None);
    assert!(
        matches!(
            &sidecar[0].outcome,
            ProducedListOutcome::Broken {
                state: BrokenProducedListState::Waiting,
                error,
            } if error.contains("invalid Produces:")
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
    assert!(text.contains("invalid Produces:"), "{text}");
}

#[tokio::test]
async fn a_merge_without_commit_persists_none_commit_and_declared_path() {
    use agent_core::ids::{BranchName, ItemId};
    use agent_core::repo_path::RepoPath;
    use agent_core::state::{CommitId, MergeReceipt, PrNumber, PullRequest, Timestamp};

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

    let (mut owner, clock) = owner_for_rig(&rig).await;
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
    assert_eq!(sidecar.len(), 1);
    assert_eq!(sidecar[0].commit, None);
    assert_eq!(
        sidecar[0].path.as_ref().map(RepoPath::as_str),
        Some("tasks/follow-up.md")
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
}

/// Runs a team that merges item 1.1 producing `tasks/follow-up.md` and waits for question 1 on its lead.
async fn start_and_merge_produced(rig: &mut Rig) -> (agent_core::ids::TeamId, TaskId) {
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
    drop(wait_for_produced_question(rig, &lead, 1).await);
    (team, lead)
}

#[tokio::test]
async fn answer_a_starts_the_produced_list_as_a_new_team() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;

    let state = rig.state();
    let started = state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("answering `a` must start the produced task list as a new team");
    assert_eq!(started.follow_up_of(), None);
    assert_eq!(started.merge(), MergeMode::Autopilot);
    assert_eq!(started.crew().coordinator().map(|m| m.agent().name()), Some("inv-lead"));
    let members: Vec<&str> = started
        .crew()
        .roster()
        .into_iter()
        .map(|(_, m)| m.agent().name())
        .collect();
    assert_eq!(members, vec!["inv-lead", "claude-1"]);
    let items: Vec<String> = started.task_list().list().items().map(|i| i.id.to_string()).collect();
    assert_eq!(items, vec!["1.1", "1.2", "2.1"]);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn answer_run_starts_it_with_the_named_agents() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;

    answer_produced(&rig, &lead, 1, "run: claude-1 inv-lead").await;
    rig.status_is(&lead, TaskStatus::Done).await;

    let state = rig.state();
    let started = state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("answering `run:` must start the produced task list as a new team");
    assert_eq!(started.follow_up_of(), None);
    assert_eq!(started.crew().coordinator().map(|m| m.agent().name()), Some("claude-1"));
    let members: Vec<&str> = started
        .crew()
        .roster()
        .into_iter()
        .map(|(_, m)| m.agent().name())
        .collect();
    assert_eq!(members, vec!["claude-1", "inv-lead"]);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn answer_b_starts_nothing() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (_producing, lead) = start_and_merge_produced(&mut rig).await;

    answer_produced(&rig, &lead, 1, "b").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    looked_again(&rig).await;

    assert_eq!(rig.state().teams().len(), 1);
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
async fn the_new_team_starts_at_the_merge_commit() {
    let mut rig = produced_question_rig(APPROVE).await;
    let initial_main = String::from_utf8(
        std::process::Command::new("git")
            .args(["-C", rig.repo.to_str().unwrap(), "rev-parse", "main"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let initial_main = initial_main.trim().to_owned();

    let (producing, lead) = start_and_merge_produced(&mut rig).await;
    let sidecar = read_sidecar(&rig, &lead);
    let merge_commit = sidecar[0]
        .commit
        .as_ref()
        .expect("merge commit recorded")
        .as_str()
        .to_owned();
    assert_ne!(initial_main, merge_commit);

    // Local checkout `main` is still at the pre-merge commit.
    let checkout_main = String::from_utf8(
        std::process::Command::new("git")
            .args(["-C", rig.repo.to_str().unwrap(), "rev-parse", "main"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(checkout_main.trim(), initial_main);

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;

    let state = rig.state();
    let started = state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("new team started");
    let new_lead = started.crew().roster()[0].1.task().clone();
    let worktree = rig.home.worktree_dir(started.repo(), &new_lead);
    assert!(
        worktree.join("tasks/follow-up.md").is_file(),
        "new team worktree must contain the merged produced task list"
    );
    let is_ancestor = std::process::Command::new("git")
        .args([
            "-C",
            worktree.to_str().unwrap(),
            "merge-base",
            "--is-ancestor",
            &merge_commit,
            "HEAD",
        ])
        .status()
        .unwrap();
    assert!(
        is_ancestor.success(),
        "new team worktree HEAD must be at or after merge commit {merge_commit}"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_refused_start_is_asked_again_with_its_reason() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;

    // Answer with an unknown agent: start is refused and re-asked as question 2 with the reason.
    answer_produced(&rig, &lead, 1, "run: unknown-agent").await;
    let lead_for_wait = lead.clone();
    rig.state_where("refusal re-asked as question 2 or lead closed", move |s| {
        s.find_task(&lead_for_wait).is_some_and(|f| {
            f.member.status() == TaskStatus::Done || f.member.open_question().map(|q| q.number().get()) == Some(2)
        })
    })
    .await;

    let after_refusal = rig.state();
    assert_eq!(after_refusal.teams().len(), 1, "refused start must not create a team");
    let found = after_refusal.find_task(&lead).expect("lead present");
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.open_question().map(|q| q.number().get()), Some(2));

    let q2 = wait_for_produced_question(&rig, &lead, 2).await;
    assert!(
        q2.contains("unknown-agent"),
        "question 2 must explain the refusal: {q2}"
    );
    assert!(q2.contains("a) Start it with the recommended agents"), "{q2}");
    assert!(q2.contains("run: <agent>"), "{q2}");
    assert!(q2.contains("b) Do not start it"), "{q2}");

    // Answering question 2 with `a` starts the new team and closes the producing team.
    answer_produced(&rig, &lead, 2, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    assert!(
        rig.state().teams().iter().any(|t| t.id() != &producing),
        "answering the re-asked question with `a` must start the new team"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_refused_base_is_asked_again_with_its_reason() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (_producing, lead) = start_and_merge_produced(&mut rig).await;

    // Make local `main` have an unpushed commit so preflight_base refuses the start.
    let status = std::process::Command::new("git")
        .args([
            "-C",
            rig.repo.to_str().unwrap(),
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "local unpushed",
        ])
        .status()
        .unwrap();
    assert!(status.success());

    answer_produced(&rig, &lead, 1, "a").await;
    let lead_for_wait = lead.clone();
    rig.state_where("refused base re-asked as question 2 or lead closed", move |s| {
        s.find_task(&lead_for_wait).is_some_and(|f| {
            f.member.status() == TaskStatus::Done || f.member.open_question().map(|q| q.number().get()) == Some(2)
        })
    })
    .await;

    let after = rig.state();
    assert_eq!(after.teams().len(), 1);
    let found = after.find_task(&lead).expect("lead present");
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.open_question().map(|q| q.number().get()), Some(2));
    let q2 = wait_for_produced_question(&rig, &lead, 2).await;
    assert!(
        q2.contains("absent from origin/main"),
        "question 2 must report the unpushed base refusal: {q2}"
    );
    assert!(q2.contains("a) Start it with the recommended agents"), "{q2}");

    answer_produced(&rig, &lead, 2, "b").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    assert_eq!(rig.state().teams().len(), 1);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn an_interrupted_approved_start_is_held_open_and_recovered_on_restart() {
    use agent_core::state::AnsweredVia;
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;
    rig.stop().await.unwrap();

    // Simulate a crash after settle persisted Valid::Start and closed question 1, before the new team was created.
    let mut sidecar = read_sidecar(&rig, &lead);
    assert_eq!(sidecar.len(), 1);
    match &mut sidecar[0].outcome {
        ProducedListOutcome::Valid { recommended, state, .. } => {
            *state = ProducedListQuestionState::Start {
                agents: recommended.clone(),
            };
        }
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    }
    sidecar[0].start = ProducedListStart::Idle;
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();

    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    let answered_at = member.open_question().expect("open question 1").asked_at();
    member
        .answer_question(NonZeroU32::MIN, answered_at, AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    // While unresolved, produced_list_question_open must hold the producing team open.
    let (mut owner, _clock) = owner_for_rig(&rig).await;
    owner
        .watch
        .produced_list_questions
        .insert(lead.clone(), sidecar.clone());
    assert!(
        owner.produced_list_question_open(&producing),
        "unresolved Valid::Start must keep the producing team open"
    );
    drop(owner);

    // Restarting must recover the approved start, create the new team, settle started_team, and close the producer.
    rig.start().await;
    rig.status_is(&lead, TaskStatus::Done).await;
    let state = rig.state();
    let started = state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("interrupted approved start must be recovered on restart");
    assert_eq!(started.follow_up_of(), None);
    let started_id = started.id().clone();
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert_eq!(settled[0].start, ProducedListStart::Started { team: started_id });
}

#[tokio::test]
async fn a_started_produced_list_is_not_duplicated_on_restart() {
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    let started_id = rig
        .state()
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("new team started")
        .id()
        .clone();
    rig.stop().await.unwrap();

    // Durable settlement records ProducedListStart::Started in produced-lists.json.
    let settled = read_sidecar(&rig, &lead);
    assert_eq!(
        settled[0].start,
        ProducedListStart::Started {
            team: started_id.clone()
        },
        "successful start must durably record started team"
    );

    // Restarting after durable settlement must not duplicate the team.
    rig.start().await;
    looked_again(&rig).await;
    assert_eq!(rig.state().teams().len(), 2);
    rig.stop().await.unwrap();

    // Simulate a crash after the new team was saved to state.json with Reserved, before Started was persisted.
    let mut unsettled = read_sidecar(&rig, &lead);
    unsettled[0].start = ProducedListStart::Reserved {
        team: started_id.clone(),
    };
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &unsettled).await.unwrap();
    drop(store);

    rig.start().await;
    looked_again(&rig).await;
    assert_eq!(
        rig.state().teams().len(),
        2,
        "restart after creation before reply was consumed must not duplicate the team"
    );
    rig.stop().await.unwrap();

    let reconciled = read_sidecar(&rig, &lead);
    assert_eq!(
        reconciled[0].start,
        ProducedListStart::Started { team: started_id },
        "reconciliation must durably record the existing started team"
    );
}

#[tokio::test]
async fn a_comparison_failure_is_asked_again_with_its_reason() {
    use agent_core::state::CommitId;
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (_producing, lead) = start_and_merge_produced(&mut rig).await;
    rig.stop().await.unwrap();

    // Point the sidecar at a missing commit so `git merge-base --is-ancestor` fails with an error.
    let mut sidecar = read_sidecar(&rig, &lead);
    let missing_commit = CommitId::try_from("000000000000000000000000000000000000dead".to_owned()).unwrap();
    sidecar[0].commit = Some(missing_commit);
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();
    drop(store);

    rig.start().await;
    answer_produced(&rig, &lead, 1, "a").await;
    let lead_for_wait = lead.clone();
    rig.state_where("comparison failure re-asked as question 2 or lead closed", move |s| {
        s.find_task(&lead_for_wait).is_some_and(|f| {
            f.member.status() == TaskStatus::Done || f.member.open_question().map(|q| q.number().get()) == Some(2)
        })
    })
    .await;

    let after = rig.state();
    assert_eq!(
        after.teams().len(),
        1,
        "ancestry comparison failure must not start a team"
    );
    let found = after.find_task(&lead).expect("lead present");
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.open_question().map(|q| q.number().get()), Some(2));
    let q2 = wait_for_produced_question(&rig, &lead, 2).await;
    assert!(
        q2.contains("cannot compare merge commit"),
        "question 2 must report the ancestry comparison failure: {q2}"
    );
    assert!(q2.contains("a) Start it with the recommended agents"), "{q2}");

    answer_produced(&rig, &lead, 2, "b").await;
    rig.status_is(&lead, TaskStatus::Done).await;
    assert_eq!(rig.state().teams().len(), 1);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn an_unrelated_matching_preexisting_team_is_not_claimed_on_restart() {
    use agent_core::state::AnsweredVia;
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;

    let mut sidecar = read_sidecar(&rig, &lead);
    assert_eq!(sidecar.len(), 1);
    let (produced_text, recommended) = match &sidecar[0].outcome {
        ProducedListOutcome::Valid { text, recommended, .. } => (text.clone(), recommended.clone()),
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    };

    // Start an unrelated manual team with the exact same repo, merge mode, list text, coordinator, and roster
    // before the produced-list question is approved.
    let (unrelated, _) = rig
        .run(
            &["inv-lead", "claude-1"],
            &produced_text,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    assert_ne!(unrelated, producing);
    rig.stop().await.unwrap();

    // Simulate a crash after the human approved question 1 (Valid::Start), before the approved start created its team.
    match &mut sidecar[0].outcome {
        ProducedListOutcome::Valid { state, .. } => {
            *state = ProducedListQuestionState::Start { agents: recommended };
        }
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    }
    sidecar[0].start = ProducedListStart::Idle;
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();

    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    let answered_at = member.open_question().expect("open question 1").asked_at();
    member
        .answer_question(NonZeroU32::MIN, answered_at, AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    // Restarting must NOT claim the unrelated preexisting team; it must start a separate team for this approval.
    rig.start().await;
    rig.status_is(&lead, TaskStatus::Done).await;
    let after = rig.state();
    assert_eq!(
        after.teams().len(),
        3,
        "restart must start a separate team instead of claiming the unrelated preexisting team"
    );
    let started = after
        .teams()
        .iter()
        .find(|t| t.id() != &producing && t.id() != &unrelated)
        .expect("a separate team must be started for the approved produced list");
    assert_eq!(started.follow_up_of(), None);
    let started_id = started.id().clone();
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert_eq!(
        settled[0].start,
        ProducedListStart::Started { team: started_id },
        "start must record the newly created team, not the unrelated preexisting one"
    );
}

#[test]
fn docs_example_parses_with_investigator_tier() {
    use std::path::Path;

    use agent_core::ids::ItemId;
    use agent_core::kinds::Tier;
    use agent_core::task_list::check_like_run;

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/task-list-produces.md");
    let text = std::fs::read_to_string(&path).expect("read docs/examples/task-list-produces.md");
    let list = check_like_run(&text).expect("example must pass check_like_run");
    let item: ItemId = "1.1".parse().unwrap();
    assert_eq!(
        list.required_tier(item),
        Some(Tier::Investigator),
        "item 1.1 in docs/examples/task-list-produces.md must require Tier::Investigator"
    );
    assert!(
        list.produced(item).unwrap().is_some(),
        "item 1.1 must declare Produces: task-list"
    );
    assert_eq!(
        list.items().count(),
        1,
        "example must not duplicate the produced list's work in a second stage of the same team"
    );
}

#[tokio::test]
async fn deferred_refusal_survives_restart_with_its_reason() {
    use agent_core::config::AbsolutePath;
    use agent_core::protocol::AgentList;
    use agent_core::state::{AnsweredVia, Question};
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (_producing, lead) = start_and_merge_produced(&mut rig).await;
    rig.stop().await.unwrap();

    // Put an approved start for an unknown agent in the sidecar while question 2 blocks re-asking.
    let mut sidecar = read_sidecar(&rig, &lead);
    let bad_agents = AgentList::try_from(vec!["unknown-agent".parse::<AgentName>().unwrap()]).unwrap();
    match &mut sidecar[0].outcome {
        ProducedListOutcome::Valid { state, .. } => {
            *state = ProducedListQuestionState::Start { agents: bad_agents };
        }
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    }
    sidecar[0].start = ProducedListStart::Idle;
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();

    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    let asked_at = member.open_question().expect("open question 1").asked_at();
    member
        .answer_question(NonZeroU32::MIN, asked_at, AnsweredVia::SavedFile, None)
        .unwrap();
    let q2_num = NonZeroU32::new(2).unwrap();
    let q2_path = AbsolutePath::try_from(rig.home.questions_file(&lead, q2_num).to_str().unwrap().to_owned()).unwrap();
    member.ask_question(Question::new(q2_num, q2_path, asked_at)).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    // Start the daemon: recovery tries unknown-agent, gets refused, resets to Deferred, and defers behind question 2.
    rig.start().await;
    let lead_for_wait = lead.clone();
    let home_for_wait = rig.home.clone();
    rig.state_where("unknown-agent refusal persisted as Deferred", move |_| {
        let path = home_for_wait.produced_list_file(&lead_for_wait);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return false;
        };
        let Ok(qs) = serde_json::from_str::<Vec<ProducedListQuestion>>(&raw) else {
            return false;
        };
        matches!(
            qs.first().map(|q| &q.outcome),
            Some(ProducedListOutcome::Valid {
                state: ProducedListQuestionState::Deferred,
                ..
            })
        )
    })
    .await;
    rig.stop().await.unwrap();

    // Restart with question 2 answered so the deferred refusal is now asked as question 3.
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    member
        .answer_question(q2_num, asked_at, AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    rig.start().await;
    let q3 = wait_for_produced_question(&rig, &lead, 3).await;
    assert!(
        q3.contains("unknown-agent"),
        "deferred refusal must retain its reason across daemon restart: {q3}"
    );
    assert!(q3.contains("a) Start it with the recommended agents"), "{q3}");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn origin_ahead_of_merge_commit_starts_at_origin_tip() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;

    // Advance origin/main one commit beyond the merge commit using a temporary clone.
    let origin_url = String::from_utf8(
        Command::new("git")
            .args(["-C", rig.repo.to_str().unwrap(), "remote", "get-url", "origin"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let origin_url = origin_url.trim().to_owned();
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["clone", &origin_url, tmp.path().to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(tmp.path().join("later.txt"), "after merge\n").unwrap();
    for args in [
        &["config", "user.name", "Tester"][..],
        &["config", "user.email", "tester@example.com"][..],
        &["add", "later.txt"][..],
        &["commit", "-m", "advance origin main"][..],
        &["push", "origin", "main"][..],
    ] {
        assert!(
            Command::new("git")
                .args(["-C", tmp.path().to_str().unwrap()])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let origin_tip = String::from_utf8(
        Command::new("git")
            .args(["-C", tmp.path().to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let origin_tip = origin_tip.trim().to_owned();

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;

    let state = rig.state();
    let started = state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("new team started");
    let new_lead = started.crew().roster()[0].1.task().clone();
    let worktree = rig.home.worktree_dir(started.repo(), &new_lead);
    let head = String::from_utf8(
        Command::new("git")
            .args(["-C", worktree.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        head.trim(),
        origin_tip,
        "when origin/main is ahead of the merge commit, the new team must start at origin/main"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn origin_without_merge_commit_starts_at_merge_commit() {
    let mut rig = produced_question_rig(APPROVE).await;
    let initial_main = String::from_utf8(
        Command::new("git")
            .args(["-C", rig.repo.to_str().unwrap(), "rev-parse", "main"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let initial_main = initial_main.trim().to_owned();

    let (producing, lead) = start_and_merge_produced(&mut rig).await;
    let sidecar = read_sidecar(&rig, &lead);
    let merge_commit = sidecar[0]
        .commit
        .as_ref()
        .expect("merge commit recorded")
        .as_str()
        .to_owned();

    // Move origin's refs/heads/main back to the pre-merge commit so origin/main does not contain merge_commit.
    let origin_url = String::from_utf8(
        Command::new("git")
            .args(["-C", rig.repo.to_str().unwrap(), "remote", "get-url", "origin"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let origin_url = origin_url.trim().to_owned();
    assert!(
        Command::new("git")
            .args(["-C", &origin_url, "update-ref", "refs/heads/main", &initial_main,])
            .status()
            .unwrap()
            .success()
    );

    answer_produced(&rig, &lead, 1, "a").await;
    rig.status_is(&lead, TaskStatus::Done).await;

    let state = rig.state();
    let started = state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("new team started");
    let new_lead = started.crew().roster()[0].1.task().clone();
    let worktree = rig.home.worktree_dir(started.repo(), &new_lead);
    let head = String::from_utf8(
        Command::new("git")
            .args(["-C", worktree.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(
        head.trim(),
        merge_commit,
        "when origin/main does not contain the merge commit, the new team must start at the merge commit"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn stale_reservation_absent_from_state_retries_start_on_restart() {
    use agent_core::ids::TeamId;
    use agent_core::state::AnsweredVia;
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;
    rig.stop().await.unwrap();

    let phantom: TeamId = "team-20261111-193001-dead".parse().unwrap();
    let mut sidecar = read_sidecar(&rig, &lead);
    match &mut sidecar[0].outcome {
        ProducedListOutcome::Valid { recommended, state, .. } => {
            *state = ProducedListQuestionState::Start {
                agents: recommended.clone(),
            };
        }
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    }
    sidecar[0].start = ProducedListStart::Reserved { team: phantom.clone() };
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();

    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    let answered_at = member.open_question().expect("open question 1").asked_at();
    member
        .answer_question(NonZeroU32::MIN, answered_at, AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    rig.start().await;
    rig.status_is(&lead, TaskStatus::Done).await;
    let after = rig.state();
    assert_eq!(
        after.teams().len(),
        2,
        "a reservation naming a team absent from state.json must retry and start a new team"
    );
    let started = after
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("new team started");
    assert_ne!(started.id(), &phantom);
    let started_id = started.id().clone();
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert_eq!(settled[0].start, ProducedListStart::Started { team: started_id });
}

#[tokio::test]
async fn pending_start_ignores_duplicate_request() {
    use agent_core::state::AnsweredVia;
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;
    rig.stop().await.unwrap();

    let mut sidecar = read_sidecar(&rig, &lead);
    match &mut sidecar[0].outcome {
        ProducedListOutcome::Valid { recommended, state, .. } => {
            *state = ProducedListQuestionState::Start {
                agents: recommended.clone(),
            };
        }
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    }
    sidecar[0].start = ProducedListStart::Idle;
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();
    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    let answered_at = member.open_question().expect("open question 1").asked_at();
    member
        .answer_question(NonZeroU32::MIN, answered_at, AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    let (mut owner, _clock) = owner_for_rig(&rig).await;
    owner
        .watch
        .produced_list_starts
        .pending
        .insert((producing.clone(), sidecar[0].item, sidecar[0].pr));
    owner.recover_produced_list_questions().await.unwrap();
    assert!(
        owner.watch.produced_list_starts.answers.is_empty(),
        "a start already in flight in pending must not be started a second time"
    );
    assert_eq!(owner.parts.state.teams().len(), 1);
}

#[tokio::test]
async fn crash_between_state_save_and_reply_settlement_does_not_duplicate() {
    use agent_core::state::AnsweredVia;
    use agent_runtime::store::StateStore;

    let mut rig = produced_question_rig(APPROVE).await;
    let (producing, lead) = start_and_merge_produced(&mut rig).await;
    rig.stop().await.unwrap();

    let mut sidecar = read_sidecar(&rig, &lead);
    match &mut sidecar[0].outcome {
        ProducedListOutcome::Valid { recommended, state, .. } => {
            *state = ProducedListQuestionState::Start {
                agents: recommended.clone(),
            };
        }
        other @ ProducedListOutcome::Broken { .. } => panic!("expected Valid outcome, got {other:?}"),
    }
    sidecar[0].start = ProducedListStart::Idle;
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    store.save_produced_list_questions(&lead, &sidecar).await.unwrap();
    let mut state = store.load().await.unwrap();
    let mut member = state.find_task_mut(&lead).unwrap().1;
    let answered_at = member.open_question().expect("open question 1").asked_at();
    member
        .answer_question(NonZeroU32::MIN, answered_at, AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    store.save(&state).await.unwrap();
    drop(store);

    // Run recovery on an Owner directly so start_formed_run reserves and saves state.json, then drop the Owner
    // BEFORE produced_list_answer_done consumes the reply (real crash window).
    let (mut owner, _clock) = owner_for_rig(&rig).await;
    owner.recover_produced_list_questions().await.unwrap();
    let started_id = owner
        .parts
        .state
        .teams()
        .iter()
        .find(|t| t.id() != &producing)
        .expect("start_formed_run must have saved the new team to state.json")
        .id()
        .clone();
    drop(owner);

    let after_crash = read_sidecar(&rig, &lead);
    assert_eq!(
        after_crash[0].start,
        ProducedListStart::Reserved {
            team: started_id.clone()
        },
        "pre-save reservation must already be persisted before reply settlement"
    );

    // Restarting must reconcile the Reserved team into Started without creating a duplicate team.
    rig.start().await;
    rig.status_is(&lead, TaskStatus::Done).await;
    looked_again(&rig).await;
    assert_eq!(
        rig.state().teams().len(),
        2,
        "restart after pre-settlement crash must not duplicate the team"
    );
    rig.stop().await.unwrap();

    let settled = read_sidecar(&rig, &lead);
    assert_eq!(settled[0].start, ProducedListStart::Started { team: started_id });
}

#[tokio::test]
async fn origin_url_discovery_failure_returns_error() {
    let mut rig = produced_question_rig(APPROVE).await;
    let (_producing, lead) = start_and_merge_produced(&mut rig).await;

    // Corrupt remote.origin.url with non-UTF-8 bytes so `git remote get-url origin` exits 0 with invalid UTF-8
    // (GitError::NotUtf8, not GitError::Failed for a missing remote).
    let cfg_path = rig.repo.join(".git/config");
    let mut cfg = std::fs::read(&cfg_path).unwrap();
    let marker = b"url = ";
    let pos = cfg
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("origin url entry in .git/config");
    let line_end = cfg[pos..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(cfg.len(), |i| pos + i);
    cfg.splice(pos + marker.len()..line_end, b"/tmp/\xff\xfe".iter().copied());
    std::fs::write(&cfg_path, &cfg).unwrap();

    answer_produced(&rig, &lead, 1, "a").await;
    let lead_for_wait = lead.clone();
    rig.state_where("origin_url failure re-asked as question 2 or lead closed", move |s| {
        s.find_task(&lead_for_wait).is_some_and(|f| {
            f.member.status() == TaskStatus::Done || f.member.open_question().map(|q| q.number().get()) == Some(2)
        })
    })
    .await;

    let after = rig.state();
    assert_eq!(
        after.teams().len(),
        1,
        "origin_url discovery failure must refuse the start rather than falling back to merge commit"
    );
    let found = after.find_task(&lead).expect("lead present");
    assert_eq!(found.member.status(), TaskStatus::Questions);
    assert_eq!(found.member.open_question().map(|q| q.number().get()), Some(2));
    let q2 = wait_for_produced_question(&rig, &lead, 2).await;
    assert!(
        q2.contains("cannot inspect origin remote"),
        "question 2 must report the origin remote discovery error: {q2}"
    );
    rig.stop().await.unwrap();
}
