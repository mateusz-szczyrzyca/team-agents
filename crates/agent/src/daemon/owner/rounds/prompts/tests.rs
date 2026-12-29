//! Reviewed-head gate provenance and its absence.
use super::*;
use agent_core::config::Language;
use agent_core::state::{GateOutcome, GateRecord, GateResult, GateTree};
use std::path::Path;

#[tokio::test]
async fn reviewers_reuse_only_the_gate_of_the_reviewed_head() {
    let texts = AutopilotPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let head: CommitId = "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap();
    let mut record = GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head: head.clone(),
            finished_at: "2026-11-19T09:30:00Z".parse().unwrap(),
            outcome: GateOutcome::Passed,
            log: "/tmp/tasks/task-1/gate-2.log".parse().unwrap(),
            check: None,
        },
    };
    assert_eq!(
        review_gate(&texts, &head, Some(&record)).unwrap(),
        include_str!("gate-present.md").trim_end()
    );
    record.result.head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap();
    for record in [Some(&record), None] {
        assert_eq!(
            review_gate(&texts, &head, record).unwrap(),
            include_str!("gate-absent.md").trim_end()
        );
    }
}

#[tokio::test]
async fn review_gate_in_formats_finished_time_in_the_daemon_zone() {
    use agent_core::local_time::Zone;
    let texts = AutopilotPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let head: CommitId = "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap();
    let record = GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head: head.clone(),
            finished_at: "2026-11-19T09:30:00Z".parse().unwrap(),
            outcome: GateOutcome::Passed,
            log: "/tmp/tasks/task-1/gate-2.log".parse().unwrap(),
            check: None,
        },
    };
    let east = Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("valid"));

    let rendered = review_gate_in(&texts, &head, Some(&record), east).unwrap();

    assert!(rendered.contains("Finished: 2026-11-19 10:30:00."), "{rendered}");
}

// Rule: the findings file is named only where it is: a pass begun before the file was kept, or one whose file could not be
// written, is not sent to a file that is not there.
#[tokio::test]
async fn the_findings_file_is_named_only_when_it_exists() {
    let texts = AutopilotPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fix-pass-findings.md");

    let missing = findings_file_line(&texts, &file).unwrap();
    std::fs::write(&file, "findings").unwrap();
    let present = findings_file_line(&texts, &file).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let a_directory = findings_file_line(&texts, &file).unwrap();

    assert_eq!(missing, None);
    assert!(present.is_some_and(|line| line.contains(&file.display().to_string())));
    assert_eq!(a_directory, None);
}

/// The fields `event` and `error` of the events logged while it is installed.
#[derive(Clone, Default)]
struct Logged(std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>);

/// Collects the two fields of one event.
#[derive(Default)]
struct Fields {
    /// The text of the field `event`.
    event: String,
    /// The text of the field `error`.
    error: String,
}

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "event" => self.event = format!("{value:?}"),
            "error" => self.error = format!("{value:?}"),
            _ => {}
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "event" => self.event = value.to_owned(),
            "error" => self.error = value.to_owned(),
            _ => {}
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Logged {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push((fields.event, fields.error));
    }
}

/// The prompt texts of the repository.
async fn repository_texts() -> AutopilotPrompts {
    AutopilotPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap()
}

/// Git in `dir`, with an identity of no importance.
fn git_in(dir: &Path) -> Git {
    Git::new(
        AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
        CommitIdentity::new("Example".to_owned(), "agent@example.com".to_owned(), None),
    )
}

// Rule: a branch that git cannot read is logged with git's answer and leaves the fix pass without the text about another
// branch, as the checkout before a run does: the pass is not refused for it.
#[tokio::test]
async fn an_unreadable_branch_gives_no_other_branch_text_and_is_logged() {
    use tracing_subscriber::layer::SubscriberExt;

    let texts = repository_texts().await;
    let not_a_repository = tempfile::tempdir().unwrap();
    let logged = Logged::default();
    let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));

    let text = other_branch_text(&texts, &git_in(not_a_repository.path()), &"item-1".parse().unwrap())
        .await
        .unwrap();

    assert_eq!(text, None);
    // The runtime logs its own record of the failed call, which has no `error` field.
    let told: Vec<_> = logged
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, error)| !error.is_empty())
        .cloned()
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, LogEvent::GitCallFailed.as_str());
    assert!(told[0].1.contains("current branch failed"), "{told:?}");
}

// Rule: a worktree that has another branch out is told so, and one that has the item's branch out is not.
#[tokio::test]
async fn the_other_branch_text_names_both_branches_only_for_another_branch() {
    let texts = repository_texts().await;
    let repository = tempfile::tempdir().unwrap();
    let git = git_in(repository.path());
    for args in [
        &["init", "-q", "-b", "other"][..],
        &[
            "-c",
            "user.name=Example",
            "-c",
            "user.email=agent@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "First",
        ][..],
    ] {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(repository.path())
            .status()
            .unwrap();
        assert!(done.success());
    }

    let item: BranchName = "item-1".parse().unwrap();
    let told = other_branch_text(&texts, &git, &item).await.unwrap().unwrap();
    let own = other_branch_text(&texts, &git, &"other".parse().unwrap())
        .await
        .unwrap();

    assert!(told.contains("Your worktree has `other` out"), "{told}");
    assert!(told.contains("git switch item-1"), "{told}");
    assert_eq!(own, None);
}

#[tokio::test]
async fn a_missing_conflict_investigator_answer_refuses_the_extra_pass() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing-answer.md");
    let result = conflict_investigator_answer(&path).await;
    assert!(matches!(result, Err(SectionError::MissingInvestigationAnswer { path: missing }) if missing == path));
}

#[tokio::test]
async fn a_per_item_member_fixes_its_own_pull_request_not_the_integration_branch() {
    let texts = repository_texts().await;
    let integration = "agents/claude-1/task-20261111-153002-k3x9-integration";

    let per_item = render_member_fix(&texts, PublicationMode::PerItem, integration).unwrap();
    assert!(per_item.contains("Your item's pull request"), "{per_item}");
    assert!(!per_item.contains("Your coordinator publishes"), "{per_item}");

    let old = render_member_fix(&texts, PublicationMode::Integration, integration).unwrap();
    assert_eq!(
        old,
        texts
            .render(
                AutopilotPrompt::ReviewMemberFix,
                &Variables::new().with("integration", integration).unwrap()
            )
            .unwrap()
    );
    assert!(old.contains("Your coordinator publishes"), "{old}");
    assert!(old.contains(integration), "{old}");
}

/// Fixture that builds a real `review_request` against a temporary `AGENTS_HOME`, git repository and `history.db`.
struct ReviewAnswersRig {
    /// Reviewer's git worktree inside `daemon.home`.
    worktree: std::path::PathBuf,
    /// Temporary `AGENTS_HOME` and daemon fixtures.
    daemon: crate::daemon::owner::fixture::Daemon,
    /// The open round of item 1.1.
    round: agent_core::ids::RoundId,
    /// The history database in `daemon.home.history_file()`.
    history: agent_runtime::history::HistoryDb,
}

/// Builds the [`agent_core::state::State`] for [`ReviewAnswersRig`] with item `item` in review on `round`.
fn review_answers_state(
    item: ItemId,
    round: &agent_core::ids::RoundId,
    verification: bool,
) -> agent_core::state::State {
    use crate::fixtures::{at, investigator, member, normal, pr, repo, task, team_id};
    use agent_core::config::ReviewCount;
    use agent_core::state::{
        Crew, Findings, ItemPhase, MergeMode, Review, ReviewOutcome, State, TaskListText, Team, TeamMembers,
    };

    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n    Do the item.\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, normal("claude-1")),
            members: vec![member(2, normal("claude-2"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round.clone(), Some(item), at(100)).unwrap();
    team.advance_item(
        item,
        ItemPhase::InProgress {
            assignee: "claude-2".parse().unwrap(),
            branch: "agents/claude-2/item-1-1".parse().unwrap(),
        },
    )
    .unwrap();
    if verification {
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![Review {
                    reviewer: "inv-1".parse().unwrap(),
                    task: task(3),
                    requested_at: at(101),
                    outcome: ReviewOutcome::Submitted {
                        verdict: agent_core::status::ReviewVerdict::RequestChanges,
                        at: at(102),
                    },
                }],
            },
        )
        .unwrap();
        {
            let mut progress = team.item_mut(item).unwrap();
            progress.start_findings();
            *progress.findings_mut().unwrap() = Findings::verifying(ReviewCount::default());
        }
        team.advance_item(
            item,
            ItemPhase::Fixing {
                pr: pr(1),
                assignee: "claude-2".parse().unwrap(),
                branch: "agents/claude-2/item-1-1".parse().unwrap(),
            },
        )
        .unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![Review {
                    reviewer: "inv-1".parse().unwrap(),
                    task: task(3),
                    requested_at: at(103),
                    outcome: ReviewOutcome::Pending,
                }],
            },
        )
        .unwrap();
    } else {
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pr(1),
                reviews: vec![Review {
                    reviewer: "inv-1".parse().unwrap(),
                    task: task(3),
                    requested_at: at(101),
                    outcome: ReviewOutcome::Pending,
                }],
            },
        )
        .unwrap();
    }
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
        .add_reviewer(&team_id(0), member(3, investigator("inv-1")))
        .unwrap();
    state
}

impl ReviewAnswersRig {
    /// Creates a rig whose reviewer (`task(3)`) has a pending review on item `1.1`, either a first review
    /// (`verification = false`) or verification pass 2 (`verification = true`).
    fn new(verification: bool) -> Self {
        use crate::fixtures::{at, repo, task, team_id};
        use agent_core::history::{ItemText, MaxTextBytes, Record, RoundOpening, RoundSubject, TeamStart};
        use agent_core::state::MergeMode;
        use agent_runtime::history::{HistoryDb, Store};

        let item: ItemId = "1.1".parse().unwrap();
        let round: agent_core::ids::RoundId = "round-20261115-090000-answ".parse().unwrap();
        let state = review_answers_state(item, &round, verification);

        let daemon = crate::daemon::owner::fixture::Daemon::new(&state, None);
        let worktree = daemon.home.worktree_dir(&repo(), &task(3));
        crate::recorded_worktree::create_on_branch(&daemon.home, &worktree, "main", None, "fixture\n");
        let mut history = HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap();
        history
            .write(&[
                Record::Team(Box::new(TeamStart {
                    team: team_id(0),
                    at: at(0),
                    repo: repo().to_string(),
                    base_branch: "main".parse().unwrap(),
                    merge: MergeMode::Autopilot,
                    task_list: "Brief.\n\n1. Feature\n[ ] 1.1 Item\n    Do the item.\n".to_owned(),
                    plan: Vec::new(),
                })),
                Record::Round(Box::new(RoundOpening {
                    round: round.clone(),
                    team: team_id(0),
                    at: at(100),
                    subject: RoundSubject::Item(ItemText {
                        item,
                        title: "Item".to_owned(),
                        description: "Do the item.".to_owned(),
                        expected_result: None,
                        checks: None,
                    }),
                })),
            ])
            .unwrap();

        Self {
            worktree,
            daemon,
            round,
            history,
        }
    }

    /// Records a run of `task_id` with `role` working for this rig's open round.
    fn record_run(&mut self, run_number: u32, task_id: agent_core::ids::TaskId, role: Role, started_at: Timestamp) {
        use crate::fixtures::{run, team_id};
        use agent_core::history::{AgentIdentity, Record, RunStart, RunWhy};
        use agent_core::kinds::{CliKind, Tier};
        use agent_runtime::history::Store;

        self.history
            .write(&[Record::Run(Box::new(RunStart {
                run: run(run_number),
                team: team_id(0),
                task: task_id,
                at: started_at,
                agent: AgentIdentity {
                    name: "agent".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Claude,
                    model: None,
                },
                role,
                rounds: vec![self.round.clone()],
                why: RunWhy::FirstRun,
                prompt: "prompt".to_owned(),
                worktree: AbsolutePath::from_str(self.worktree.to_str().unwrap()).unwrap(),
                branch: "main".parse().unwrap(),
                session: None,
            }))])
            .unwrap();
    }

    /// Records a `questions_answered` daemon log row for `task_id` at `logged_at`.
    fn record_answered(&mut self, task_id: agent_core::ids::TaskId, number: Option<u32>, logged_at: Timestamp) {
        use agent_core::history::Cut;
        use agent_core::log::{LogRecord, LogTaskScope};
        use agent_runtime::history::Store;
        use std::collections::BTreeMap;

        let mut fields = BTreeMap::new();
        if let Some(number) = number {
            fields.insert("number".to_owned(), serde_json::json!(number.to_string()));
        }
        fields.insert("channel".to_owned(), serde_json::json!("agent answer"));
        self.history
            .write_logs(&[LogRecord {
                at: logged_at,
                module: "agent::daemon::owner::answers".to_owned(),
                event: LogEvent::QuestionsAnswered,
                team: None,
                task: Some(LogTaskScope::new(task_id, None)),
                message: "the questions are answered".to_owned(),
                fields,
                cut: Cut::default(),
            }])
            .unwrap();
    }

    /// Records a `questions_answered` daemon log row with a raw JSON `number` field value.
    fn record_answered_raw(
        &mut self,
        task_id: agent_core::ids::TaskId,
        number: serde_json::Value,
        logged_at: Timestamp,
    ) {
        use agent_core::history::Cut;
        use agent_core::log::{LogRecord, LogTaskScope};
        use agent_runtime::history::Store;
        use std::collections::BTreeMap;

        let mut fields = BTreeMap::new();
        fields.insert("number".to_owned(), number);
        fields.insert("channel".to_owned(), serde_json::json!("agent answer"));
        self.history
            .write_logs(&[LogRecord {
                at: logged_at,
                module: "agent::daemon::owner::answers".to_owned(),
                event: LogEvent::QuestionsAnswered,
                team: None,
                task: Some(LogTaskScope::new(task_id, None)),
                message: "the questions are answered".to_owned(),
                fields,
                cut: Cut::default(),
            }])
            .unwrap();
    }

    /// Writes `records/<task>/questions-<number>.md` in the temporary `AGENTS_HOME`.
    fn write_questions(&self, task_id: &agent_core::ids::TaskId, number: u32, content: &str) {
        let number = std::num::NonZeroU32::new(number).unwrap();
        let path = self.daemon.home.questions_file(task_id, number);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
    }

    /// Calls `review_request` for the reviewer (`task(3)`) and returns the rendered request.
    async fn request(&self) -> String {
        use crate::fixtures::task;

        let (owner, _sinks) = self.daemon.bare_owner().await;
        let texts = repository_texts().await;
        let ctx = Context {
            state: &owner.parts.state,
            settings: &owner.parts.settings,
            texts: &owner.parts.texts,
            team_texts: &owner.parts.team_texts,
            question_texts: &owner.parts.question_texts,
            rules: &owner.parts.rules,
            home: owner.parts.store.home(),
            clock: &owner.parts.clock,
            why: None,
            autopilot: Some(&texts),
            checks: None,
        };
        let found = owner.parts.state.find_task(&task(3)).unwrap();
        let task_git = agent_runtime::git::task::TaskGit::new(owner.parts.store.home().clone());
        review_request(&ctx, &task_git, &texts, &found, &self.worktree, Zone::Utc)
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn a_verification_request_lists_the_answers_of_the_round() {
    use crate::fixtures::{at, task};

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(110));
    rig.record_answered(task(2), Some(1), at(120));
    rig.write_questions(
        &task(2),
        1,
        "# Questions\n\n## 1. Allow updating the test?\na) Yes\nb) No\n\n**Recommended:** a) — required by brief\n\n**Verdict:** a)\n",
    );

    let text = rig.request().await;

    assert!(text.contains("# VERIFY THE FINDINGS"), "{text}");
    assert!(text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
    assert!(
        text.contains(&format!(
            "- {} questions-1, question 1: Allow updating the test? — a)",
            task(2)
        )),
        "{text}"
    );
    let answers_pos = text.find("# THE HUMAN'S ANSWERS IN THIS ROUND").unwrap();
    let item_pos = text.find("1.1").unwrap();
    assert!(
        answers_pos < item_pos,
        "answers section must precede item sections:\n{text}"
    );
}

#[tokio::test]
async fn an_answer_before_the_round_opened_is_not_listed() {
    use crate::fixtures::{at, task};

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(110));
    rig.record_answered(task(2), Some(1), at(99));
    rig.write_questions(&task(2), 1, "# Questions\n\n## 1. Old question?\n**Verdict:** a)\n");

    let text = rig.request().await;

    assert!(!text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
}

#[tokio::test]
async fn a_reviewers_own_answered_questions_are_not_listed() {
    use crate::fixtures::{at, task};

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(3), Role::Reviewer, at(110));
    rig.record_answered(task(3), Some(1), at(120));
    rig.write_questions(
        &task(3),
        1,
        "# Questions\n\n## 1. Reviewer question?\n**Verdict:** a)\n",
    );
    rig.record_run(2, task(4), Role::Investigator, at(111));
    rig.record_answered(task(4), Some(1), at(121));
    rig.write_questions(
        &task(4),
        1,
        "# Questions\n\n## 1. Investigator question?\n**Verdict:** b)\n",
    );
    rig.record_run(3, task(5), Role::Worker, at(112));
    rig.record_answered(task(5), Some(1), at(122));
    rig.write_questions(&task(5), 1, "# Questions\n\n## 1. Worker question?\n**Verdict:** c)\n");

    let text = rig.request().await;

    assert!(!text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
}

#[tokio::test]
async fn an_unreadable_answers_file_leaves_the_request_whole() {
    use crate::fixtures::{at, task};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(110));
    rig.record_answered(task(2), Some(1), at(120));
    // Intentionally do not create records/<task>/questions-1.md.

    let logged = Logged::default();
    let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));

    let text = rig.request().await;

    assert!(text.contains("# VERIFY THE FINDINGS"), "{text}");
    assert!(!text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
    let events: Vec<_> = logged
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(event, _)| event.clone())
        .collect();
    assert!(
        events
            .iter()
            .any(|event| event == LogEvent::QuestionsFileInvalid.as_str()),
        "expected QuestionsFileInvalid warning, got {events:?}"
    );
}

#[tokio::test]
async fn ok_is_shown_as_the_accepted_recommendation() {
    use crate::fixtures::{at, task};

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(110));
    rig.record_answered(task(2), Some(1), at(120));
    rig.write_questions(
        &task(2),
        1,
        "# Questions\n\n## 1. Keep the legacy branch?\na) keep it\nb) drop it\n\n**Recommended:** a) keep it\n\n**Verdict:** ok\n",
    );

    let text = rig.request().await;

    assert!(
        text.contains(&format!(
            "- {} questions-1, question 1: Keep the legacy branch? — accepted the recommendation: a) keep it",
            task(2)
        )),
        "{text}"
    );
}

#[tokio::test]
async fn a_first_review_request_lists_answers_in_order_and_truncates_long_verdicts() {
    use crate::fixtures::{at, task};

    let mut rig = ReviewAnswersRig::new(false);
    rig.record_run(1, task(1), Role::Coordinator, at(105));
    rig.record_run(2, task(2), Role::Member, at(110));
    // Split answer without a `number` field must be skipped.
    rig.record_answered(task(1), None, at(115));
    // Member answers at 120, coordinator answers at 130 (with a 601-char non-ASCII verdict).
    rig.record_answered(task(2), Some(1), at(120));
    rig.record_answered(task(1), Some(2), at(130));

    let exact_600: String = "é".repeat(600);
    let over_600: String = "ż".repeat(601);
    let truncated_600 = format!("{}…", "ż".repeat(600));

    rig.write_questions(
        &task(2),
        1,
        &format!("# Questions\n\n## 1. Exact limit?\n**Verdict:** {exact_600}\n"),
    );
    rig.write_questions(
        &task(1),
        2,
        &format!("# Questions\n\n## 1. Over limit?\n**Verdict:** {over_600}\n"),
    );

    let text = rig.request().await;

    assert!(text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
    let first_line = format!("- {} questions-1, question 1: Exact limit? — {exact_600}", task(2));
    let second_line = format!("- {} questions-2, question 1: Over limit? — {truncated_600}", task(1));
    assert!(text.contains(&first_line), "{text}");
    assert!(text.contains(&second_line), "{text}");
    assert!(!text.contains(&over_600), "verdict longer than 600 chars must be cut");
    assert!(
        text.find(&first_line).unwrap() < text.find(&second_line).unwrap(),
        "answers must appear in the order answered:\n{text}"
    );
}

#[tokio::test]
async fn an_answer_at_the_round_opening_time_is_listed() {
    use crate::fixtures::{at, task};

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(100));
    rig.record_answered(task(2), Some(1), at(100));
    rig.write_questions(&task(2), 1, "# Questions\n\n## 1. Opening boundary?\n**Verdict:** a)\n");

    let text = rig.request().await;

    assert!(text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
    assert!(
        text.contains(&format!(
            "- {} questions-1, question 1: Opening boundary? — a)",
            task(2)
        )),
        "{text}"
    );
}

#[tokio::test]
async fn an_unparseable_answers_file_leaves_the_request_whole() {
    use crate::fixtures::{at, task};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(110));
    rig.record_answered(task(2), Some(1), at(120));
    rig.write_questions(&task(2), 1, "not a valid questions file\n");

    let logged = Logged::default();
    let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));

    let text = rig.request().await;

    assert!(text.contains("# VERIFY THE FINDINGS"), "{text}");
    assert!(!text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
    let events: Vec<_> = logged
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(event, _)| event.clone())
        .collect();
    assert!(
        events
            .iter()
            .any(|event| event == LogEvent::QuestionsFileInvalid.as_str()),
        "expected QuestionsFileInvalid warning, got {events:?}"
    );
}

#[tokio::test]
async fn a_malformed_answered_number_is_ignored_with_a_warning() {
    use crate::fixtures::{at, task};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = ReviewAnswersRig::new(true);
    rig.record_run(1, task(2), Role::Member, at(110));
    rig.record_answered_raw(task(2), serde_json::json!("0"), at(120));
    rig.record_answered_raw(task(2), serde_json::json!(true), at(121));

    let logged = Logged::default();
    let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));

    let text = rig.request().await;

    assert!(text.contains("# VERIFY THE FINDINGS"), "{text}");
    assert!(!text.contains("# THE HUMAN'S ANSWERS IN THIS ROUND"), "{text}");
    let incomplete_count = logged
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(event, _)| event == LogEvent::HistoryRecordIncomplete.as_str())
        .count();
    assert_eq!(
        incomplete_count, 2,
        "expected two HistoryRecordIncomplete warnings for invalid string and non-string number fields"
    );
}
