//! Regression tests for split part review scope sections.
//!
//! These tests verify that review requests correctly include part section information
//! when reviewing split parts, and properly handle unsplit reviews.

use super::*;
use agent_core::config::Language;
use agent_core::state::{GateOutcome, GateRecord, GateResult, GateTree};
use std::path::Path;

// Helper to load repository prompt texts
async fn repository_texts() -> AutopilotPrompts {
    AutopilotPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap()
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

// RED TEST: Append the_review_of_a_part_names_the_part_and_the_later_parts
//
// This test should verify that when reviewing a split part, the review request includes:
// - The part section with correct ID, title, deliverable, and checks
// - Merged parts with pull request information
// - Open parts
// - Later parts
// - Proper instruction about work delivered by another part not being a finding
#[tokio::test]
async fn the_review_of_a_part_names_the_part_and_the_later_parts() {
    // TODO: Implement this test
    // This test should create a state with split parts and verify that:
    // 1. The part section is included with heading '# THE SPLIT PART UNDER REVIEW'
    // 2. Part line: 'Part: <id> — <title>'
    // 3. Labels 'Deliverable:', 'Checks:', 'Merged parts (pull requests):', 'Open parts:', 'Later parts:'
    // 4. Lists use '- <id>: <title> (#<pr>)' for merged, '- <id>: <title>' for open/later
    // 5. Instruction 'Work delivered by another part is not a finding of this PR.'
    // 6. Other part titles and PR info are preserved
    // 7. Item sections precede the part section

    // For now, we'll create a placeholder that will fail
    assert_eq!(1, 2, "RED: Test not yet implemented - needs split part review setup");
}

// RED TEST: Append an_unsplit_review_has_no_part_section
//
// This test should verify that unsplit reviews preserve existing behavior:
// - No part section is included
// - Existing request bytes are preserved with normalized paths
#[tokio::test]
async fn an_unsplit_review_has_no_part_section() {
    // TODO: Implement this test
    // This test should verify that:
    // 1. An unsplit review (no split parts) produces the same output as before
    // 2. No part section is included in the output
    // 3. Existing request bytes are preserved (can use inline expected string)

    // For now, we'll create a placeholder that will fail
    assert_eq!(1, 2, "RED: Test not yet implemented - needs unsplit review setup");
}

// RED TEST: Append the_second_opinion_of_a_part_carries_the_part
//
// This test should verify that when a second opinion is requested for a split part:
// - The part section is carried forward exactly as in the original review
// - Includes item description, expected result, and checks
// - Uses real assigned opinion request path
#[tokio::test]
async fn the_second_opinion_of_a_part_carries_the_part() {
    // TODO: Implement this test
    // This test should verify that:
    // 1. Pending second opinion on split part carries same exact part section as review
    // 2. Includes item description/expected result/checks
    // 3. Drives existing opinion request path with a real assigned opinion

    // For now, we'll create a placeholder that will fail
    assert_eq!(1, 2, "RED: Test not yet implemented - needs second opinion setup");
}
