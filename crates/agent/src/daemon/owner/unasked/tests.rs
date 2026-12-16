//! Unasked questions left behind by runs that end `DONE` or `SLEEPING`.

use std::path::Path;

use agent_core::log::LogEvent;
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::super::fixture::{Daemon, answer};
use crate::fixtures::{repo, solo_state, task};

/// An open questions file, written before a run starts to test that a stale file is not asked.
const STALE_QUESTIONS: &str = "# Questions — stale\n\n## 1. Old question?\na) keep\nb) drop\n\n**Recommended:** a) — keep (stale)\n\n**Verdict:**\n";

/// A solo daemon running `team-cli.sh` with `scenario` and debug logging enabled so `decision_taken` rows are stored.
fn solo_daemon(scenario: &str) -> Daemon {
    let daemon = Daemon::new(&solo_state(), None);
    let team_cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team-cli.sh");
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    let config = config.replace(
        "[agents.claude-1]\ncli = \"claude\"\n",
        &format!("[agents.claude-1]\ncli = \"claude\"\nargs = [\"--scenario\", \"{scenario}\"]\n"),
    );
    let mut lines: Vec<String> = config
        .lines()
        .map(|line| {
            if line.starts_with("claude = ") {
                format!("claude = \"{}\"", team_cli.display())
            } else {
                line.to_owned()
            }
        })
        .collect();
    lines.push("[log]".to_owned());
    lines.push("level = \"debug\"".to_owned());
    std::fs::write(daemon.home.config_file(), format!("{}\n", lines.join("\n"))).unwrap();

    let worktree = daemon.home.worktree_dir(&repo(), &task(1));
    crate::recorded_worktree::create_on_branch(
        &daemon.home,
        &worktree,
        crate::recorded_worktree::FIXTURE_WORK_BRANCH,
        Some(crate::recorded_worktree::FIXTURE_COMMIT_DATE),
        "fixture\n",
    );
    daemon
}

/// Checks that `scenario` puts question 1 to the human, logs `unasked_questions` with `why=File`, and runs a second
/// time with the human's answer.
async fn assert_unasked_file_is_put_to_the_human(scenario: &str) {
    let mut daemon = solo_daemon(&format!("{scenario},done"));
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Questions).await;
    let notice = daemon.notification_with("questions-1.md").await;
    assert!(notice.contains("questions-1.md"), "{notice}");

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 1);
    assert_eq!(member.questions().len(), 1);
    assert!(member.questions()[0].is_open());

    daemon.ask(answer(1, 1, &[(1, "a")])).await.unwrap();
    let final_state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(final_state.find_task(&task(1)).unwrap().member.runs().len(), 2);
    let second_prompt = daemon.recorded(1, ".fake-prompt-2");
    assert!(
        second_prompt.contains("questions number 1"),
        "second prompt did not carry the answer: {second_prompt}"
    );

    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let decisions: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("unasked_questions")
        })
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert!(
        decisions[0].fields()["result"].to_string().contains("why=File"),
        "{:?}",
        decisions[0]
    );
}

#[tokio::test]
async fn a_run_that_writes_open_questions_and_ends_done_has_them_put_to_the_human() {
    assert_unasked_file_is_put_to_the_human("ask-done").await;
}

#[tokio::test]
async fn a_run_that_writes_open_questions_and_ends_sleeping_has_them_put_to_the_human() {
    assert_unasked_file_is_put_to_the_human("ask-sleep").await;
}

#[tokio::test]
async fn a_run_that_writes_already_answered_questions_and_ends_done_stays_done() {
    let mut daemon = solo_daemon("ask-answered-done");
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.questions(), &[]);
}

#[tokio::test]
async fn a_stale_open_questions_file_from_before_the_run_is_not_asked_and_stays_unchanged() {
    let mut daemon = solo_daemon("done");
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, STALE_QUESTIONS).unwrap();
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.questions(), &[]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), STALE_QUESTIONS);
}

#[tokio::test]
async fn an_unreadable_checks_record_returns_none_and_logs_a_warning() {
    use std::sync::Arc;

    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::LogLevel;
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Setup};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Debug)]
    struct Reporter;
    impl agent_runtime::history::Reporter for Reporter {
        fn report(&self, problem: &agent_runtime::history::Problem) {
            panic!("unexpected history failure: {problem:?}");
        }
    }

    let daemon = Daemon::new(&solo_state(), None);
    let checks_path = daemon.home.checks_file(&task(1));
    std::fs::create_dir_all(checks_path.parent().unwrap()).unwrap();
    std::fs::write(&checks_path, "{not valid json").unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let history_path = daemon.home.root().join("unasked-history.db");
    let started = History::start(
        HistoryDb::open(&history_path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(Reporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Warn,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .with_subscriber(tracing_subscriber::registry().with(layer))
        .await;
    started.writer.close().unwrap();

    assert_eq!(result, None);
    let rows = Reader::open(&history_path).unwrap().daemon_logs().unwrap();
    let warnings: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::QuestionsFileInvalid)
        .collect();
    assert_eq!(warnings.len(), 1, "{rows:?}");
    assert_eq!(warnings[0].task(), Some(&task(1)));
    assert!(warnings[0].fields().contains_key("error"), "{:?}", warnings[0]);
}

/// A second valid open questions file whose text differs from [`STALE_QUESTIONS`].
const UPDATED_QUESTIONS: &str = "# Questions — updated\n\n## 1. New question?\na) ship\nb) wait\n\n**Recommended:** a) — ship (updated)\n\n**Verdict:**\n";

#[tokio::test]
async fn a_changed_existing_questions_file_triggers_file() {
    use std::num::NonZeroU32;

    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    use super::Unasked;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, STALE_QUESTIONS).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner.remember_questions_at_start(&task(1)).await;
    std::fs::write(&path, UPDATED_QUESTIONS).unwrap();

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, Some((NonZeroU32::MIN, Unasked::File)));
}

#[tokio::test]
async fn an_unreadable_start_snapshot_never_triggers_file() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, [0xff_u8, 0xfe]).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner.remember_questions_at_start(&task(1)).await;
    std::fs::write(&path, UPDATED_QUESTIONS).unwrap();

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, None);
}

#[tokio::test]
async fn a_mismatched_snapshot_number_never_triggers_file() {
    use std::num::NonZeroU32;

    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    use super::AtStart;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, UPDATED_QUESTIONS).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner
        .questions_at_start
        .insert(task(1), (NonZeroU32::new(2).unwrap(), AtStart::Absent));

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, None);
}

#[tokio::test]
async fn a_missing_start_snapshot_counts_as_absent_and_triggers_file() {
    use std::num::NonZeroU32;

    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    use super::Unasked;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, UPDATED_QUESTIONS).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, Some((NonZeroU32::MIN, Unasked::File)));
}

#[tokio::test]
async fn a_non_done_non_sleeping_end_returns_none() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    for end in [
        RunEnd::Reported {
            outcome: RunOutcome::Failed,
        },
        RunEnd::NoStatus { exit_code: Some(0) },
    ] {
        owner.remember_questions_at_start(&task(1)).await;
        std::fs::write(&path, UPDATED_QUESTIONS).unwrap();
        let result = owner.unasked_question(&task(1), &located, &end).await;
        assert_eq!(result, None, "expected None for {end:?}");
        std::fs::remove_file(&path).unwrap();
    }
}

#[tokio::test]
async fn a_checks_question_written_after_the_run_started_is_not_relayed() {
    use std::num::NonZeroU32;

    use agent_core::state::{Asked, ChecksRecord, RunEnd};
    use agent_core::status::RunOutcome;

    use crate::fixtures::at;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .begin_run("run-20261205-093000-0001".parse().unwrap(), at(1), None)
        .unwrap();
    let record = ChecksRecord {
        asked: Some(Asked {
            number: NonZeroU32::MIN,
            at: at(2),
            items: Vec::new(),
            subjects: Vec::new(),
            relays: 0,
        }),
        ..ChecksRecord::default()
    };
    owner.parts.store.save_checks_record(&task(1), &record).await.unwrap();

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, None);
}

#[tokio::test]
async fn an_already_adopted_checks_question_is_not_relayed_again() {
    use std::num::NonZeroU32;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::state::{Asked, ChecksRecord, Question, RunEnd};
    use agent_core::status::RunOutcome;

    use crate::fixtures::at;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
        member
            .ask_question(Question::new(
                NonZeroU32::MIN,
                AbsolutePath::from_str(daemon.questions_file(1, 1).to_str().unwrap()).unwrap(),
                at(1),
            ))
            .unwrap();
    }
    let record = ChecksRecord {
        asked: Some(Asked {
            number: NonZeroU32::MIN,
            at: at(1),
            items: Vec::new(),
            subjects: Vec::new(),
            relays: 0,
        }),
        ..ChecksRecord::default()
    };
    owner.parts.store.save_checks_record(&task(1), &record).await.unwrap();
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.questions()[0].number(), NonZeroU32::MIN);
    assert_eq!(super::super::start::next_number(member), NonZeroU32::new(2));

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, None);
}

/// A questions file in free form, without a `## 1.` question or a `**Verdict:**` field, as the agent of #923 wrote it.
const UNPARSED_QUESTIONS: &str = "# Question on #918\n\nMay the exhaustive log-event test get one new entry?\n";

/// Another free-form questions file whose text differs from [`UNPARSED_QUESTIONS`].
const OTHER_UNPARSED_QUESTIONS: &str = "# Question on #918, again\n\nMay the test get the new entry, yes or no?\n";

/// Ends a run of task 1 with `DONE` and returns what [`Owner::unasked_question`] finds, after `before` (if any) was on
/// disk when the run was planned and `after` (if any) when it ended.
async fn unasked_after_done(before: Option<&str>, after: &str) -> Option<(std::num::NonZeroU32, super::Unasked)> {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    if let Some(before) = before {
        std::fs::write(&path, before).unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner.remember_questions_at_start(&task(1)).await;
    std::fs::write(&path, after).unwrap();

    owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await
}

#[tokio::test]
async fn a_questions_file_that_does_not_parse_written_during_a_done_run_is_unasked() {
    use std::num::NonZeroU32;

    use super::Unasked;

    assert_eq!(
        unasked_after_done(None, UNPARSED_QUESTIONS).await,
        Some((NonZeroU32::MIN, Unasked::Unparsed))
    );
}

#[tokio::test]
async fn a_questions_file_that_does_not_parse_changed_during_a_done_run_is_unasked() {
    use std::num::NonZeroU32;

    use super::Unasked;

    assert_eq!(
        unasked_after_done(Some(UNPARSED_QUESTIONS), OTHER_UNPARSED_QUESTIONS).await,
        Some((NonZeroU32::MIN, Unasked::Unparsed))
    );
}

#[tokio::test]
async fn an_unchanged_questions_file_that_does_not_parse_is_not_asked() {
    assert_eq!(
        unasked_after_done(Some(UNPARSED_QUESTIONS), UNPARSED_QUESTIONS).await,
        None
    );
}

#[tokio::test]
async fn a_questions_file_that_is_not_utf8_written_during_a_done_run_is_unasked() {
    use std::num::NonZeroU32;

    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    use super::Unasked;

    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    owner.remember_questions_at_start(&task(1)).await;
    std::fs::write(&path, [0xff_u8, 0xfe]).unwrap();

    let result = owner
        .unasked_question(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .await;

    assert_eq!(result, Some((NonZeroU32::MIN, Unasked::Unparsed)));
}
