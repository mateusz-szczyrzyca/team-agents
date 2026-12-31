//! The owner's side of the questions: the file a run's questions leave, the watch on it, and the answers of the human —
//! from the protocol (`agent answer`, the dashboard) and from the file saved with the marker — each of which queues the
//! task again with them.
//!
//! The questions and the answers are in the file; the state keeps that questions were asked and answered, when, and
//! through which channel. What the next run is told is made from the file when that run is made ready (`start.rs`), so
//! it survives a restart of the daemon.

mod self_answer;
mod splits;

use std::collections::{BTreeSet, HashSet};
use std::num::NonZeroU32;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, ChecksPermission};
use agent_core::decide::control::{Authority, DecidedBy, Refusal};
use agent_core::history::HistoryEvent;
use agent_core::ids::{AgentName, TaskId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables, VariablesError};
use agent_core::protocol::{AnswerRequest, Client, EventKind, Failure, FailureKind, Reply};
use agent_core::state::{AnsweredVia, ChecksQuestionKind, ChecksRecord, RunEnd, Timestamp};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::agentbus::Outgoing;
use agent_runtime::history::log_decision;
use agent_runtime::notify::{MAX_TITLE_BYTES, Notification};
use agent_runtime::process::error_chain;
use agent_runtime::team_prompts::RenderTeamTextError;
use agent_runtime::text_file::replace_text_file;

use self::self_answer::{Judged, SaveJudged, Window};
use super::plan::PlanApplied;
use super::{Located, Outbound, Owner, OwnerError};
use crate::daemon::notice::Notice;
use crate::daemon::questions::watch::{Report, Saved};
use crate::daemon::questions::{self, Judgement};
use crate::daemon::settle::{Settled, after_done};
use crate::daemon::team::BusJob;

/// The questions a task waits for answers to.
struct WaitingQuestions {
    /// The task's team, role and agent.
    located: Located,
    /// The number of the questions.
    number: std::num::NonZeroU32,
    /// The questions file.
    path: std::path::PathBuf,
    /// When the questions were put to the human.
    asked_at: Timestamp,
}

/// How long after its first refusal a saved answer that still cannot be taken makes the human be told.
const TELL_NOT_TAKEN_AFTER_SECONDS: i64 = 60;

/// The saved questions files whose answers were refused because the history could not be read: the owner judges it again
/// on its ticks, and only in memory — after a restart the questions are adopted from the state again.
#[derive(Debug, Clone, Copy)]
pub(super) struct RefusedSave {
    /// The number of the questions the file holds.
    number: NonZeroU32,
    /// When the answers were first refused; the human is told once they have waited for a while.
    since: Timestamp,
    /// Whether the human was told that the answers are still not taken; the human is told at most once.
    told: bool,
}

/// The answers already sent to a run that still goes, by task and number; in memory only, so a restart tells them again
/// in the run that still goes.
#[derive(Debug, Default)]
pub(super) struct SentWhileRunning {
    /// The (task, number) answers already sent.
    pub(super) sent: HashSet<(TaskId, NonZeroU32)>,
}

/// Why `task`, which is `status`, does not wait for answers; for a task that is running it says how to answer.
fn not_waiting_message(task: &TaskId, status: TaskStatus) -> String {
    let refusal = format!("task {task} is {status}, not waiting for answers");
    match status {
        TaskStatus::Running => format!(
            "{refusal}. Save the answers in its questions file with **ANSWERED** on the last line; they are taken up when the run ends."
        ),
        TaskStatus::Queued
        | TaskStatus::Waiting
        | TaskStatus::Questions
        | TaskStatus::Paused
        | TaskStatus::Stopped
        | TaskStatus::Failed
        | TaskStatus::Done => refusal,
    }
}

/// The source of an answer, apart from the persisted [`DecidedBy`]: a tokenless legacy client and the owner both
/// persist `Human`, so only an owner-authenticated answer or the validated saved file may tell the coordinator that
/// the human answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AnswerSource {
    /// An owner-authenticated socket answer or the validated questions file the human saved.
    Human,
    /// A tokenless legacy client, a supervisor or a run; the persisted decider is kept inside.
    Other(DecidedBy),
}

impl AnswerSource {
    /// The source of a socket answer with the authority its connection granted.
    pub(super) fn from_authority(authority: &Authority) -> Self {
        if matches!(authority, Authority::Owner) {
            Self::Human
        } else {
            Self::Other(DecidedBy::from(authority))
        }
    }

    /// The decider recorded in the question state and the history.
    fn decided_by(&self) -> DecidedBy {
        match self {
            Self::Human => DecidedBy::Human,
            Self::Other(decided_by) => decided_by.clone(),
        }
    }
}

impl From<DecidedBy> for AnswerSource {
    fn from(decided_by: DecidedBy) -> Self {
        match decided_by {
            DecidedBy::Human => Self::Human,
            DecidedBy::Supervisor { .. } | DecidedBy::Run { .. } => Self::Other(decided_by),
        }
    }
}

impl From<&DecidedBy> for AnswerSource {
    fn from(decided_by: &DecidedBy) -> Self {
        Self::from(decided_by.clone())
    }
}

/// The agent the chat of a member's answered questions goes to: the team's coordinator, for a member whose file is no
/// checks file, while the coordinator is not done.
fn member_answered_coordinator(
    role: Role,
    checks: bool,
    coordinator: Option<(AgentName, TaskStatus)>,
) -> Option<AgentName> {
    let (name, status) = coordinator?;
    (role == Role::Member && !checks && status != TaskStatus::Done).then_some(name)
}

/// Quotes a member's text as data for the coordinator's chat: every line starts with `> `, and other control
/// characters and U+2028/U+2029 are escaped so no part of it can start a line or read as a heading of the harness.
fn quoted_as_data(text: &str) -> String {
    let mut quoted = String::from("> ");
    for c in text.chars() {
        match c {
            '\n' => quoted.push_str("\n> "),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => quoted.push_str(&c.escape_unicode().to_string()),
            c => quoted.push(c),
        }
    }
    quoted
}

/// Why the chat of a member's answer for the coordinator could not be made.
#[derive(Debug, thiserror::Error)]
enum MemberAnsweredError {
    /// The answers cannot be handed to a run, or the text of the questions cannot be made.
    #[error("the answers of a member cannot be given to the coordinator")]
    Answers(#[from] crate::daemon::questions::TextError),
    /// A text of a team's life cannot be rendered.
    #[error("the chat of the answers of a member cannot be rendered")]
    Render(#[from] RenderTeamTextError),
    /// A variable name of the program is not valid.
    #[error("a variable of the chat of the answers of a member is not valid")]
    Variable(#[from] VariablesError),
}

/// Warns that the answers saved for the run of `task` number `number` cannot reach it while it goes, with `what` naming
/// what failed and `error` why; the answers are still taken when the run ends.
fn warn_answers_unreachable(task: &TaskId, number: NonZeroU32, what: &str, error: &dyn std::error::Error) {
    tracing::warn!(
        event = LogEvent::BusDown.as_str(),
        task = %task,
        number = %number,
        what,
        error = %error_chain(error),
        "the answers of the run cannot reach it before it ends"
    );
}

impl Owner {
    // ---- the file of new questions --------------------------------------------------------------------------

    /// Watches the questions of `task` for the human's save and asks for the file to be opened in the editor. The file
    /// itself is not written here: its copy was published with its instructions, and a copy the human saved is kept.
    pub(super) fn watch_questions(&mut self, task: &TaskId, path: &Path) {
        self.watch_task(task);
        self.open_in_editor(task, path);
    }

    /// Publishes the running task's next question for human edits. Incomplete run text waits for another watcher event
    /// or run completion; existing human edits are preserved.
    pub(super) async fn publish_running_question(&self, task: &TaskId, number: NonZeroU32) {
        let Some(found) = self.parts.state.find_task(task) else {
            return;
        };
        if super::start::next_number(found.member) != Some(number) {
            return;
        }
        let home = self.parts.store.home();
        let run_file = home.run_questions_file(task, number);
        let Ok(loaded) = questions::read(&run_file).await else {
            return;
        };
        let text = match super::question_files::human_copy(&loaded.text, &self.parts.question_texts, task) {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the questions of the run cannot be copied for the human yet"
                );
                return;
            }
        };
        if let Err(error) = super::question_files::take_run_file(home, task, number, &text, loaded.mode).await {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "the copy of the questions for the human cannot be written"
            );
        }
    }

    /// Sends the answers the human saved for the running task `saved.task` to its run, on the bus, when it is answered,
    /// complete and for the questions the run still holds. The same (task, number) goes at most once while the run goes;
    /// what cannot reach the run is logged and never fails the save: the answers are still taken when the run ends.
    async fn send_answered_during_run(&mut self, saved: &Saved) {
        let (task, number) = (&saved.task, saved.number);
        if self.sent_while_running.sent.contains(&(task.clone(), number)) {
            return;
        }
        // Only the questions of the run that still goes are sent, and only to a task that still runs: a save for another
        // number, or for a paused, stopped or done task, waits for the run to end.
        let Some(found) = self.parts.state.find_task(task) else {
            return;
        };
        if found.member.status() != TaskStatus::Running || super::start::next_number(found.member) != Some(number) {
            return;
        }
        let home = self.parts.store.home();
        let loaded = match questions::read(&home.questions_file(task, number)).await {
            Ok(loaded) => loaded,
            Err(error) => return warn_answers_unreachable(task, number, "unreadable", &error),
        };
        // A checks or an acceptance file is judged by the steps of the run, not answered to it on the bus.
        if loaded.file.is_checks() || loaded.file.is_acceptance() {
            return;
        }
        if questions::judge(&loaded.file) != Judgement::Answered {
            return;
        }
        let text = match questions::answered_during_run_prompt(&loaded.file, number, &self.parts.question_texts) {
            Ok(text) => text,
            Err(error) => return warn_answers_unreachable(task, number, "unrenderable", &error),
        };
        let sent = match self.recipient_of(task) {
            Ok(recipient) => self.send_from_harness(&recipient, &Outgoing::Chat { text }).await,
            Err(error) => Err(error),
        };
        if let Err(source) = sent {
            return warn_answers_unreachable(task, number, "undeliverable", &source);
        }
        self.sent_while_running.sent.insert((task.clone(), number));
        self.note_message_to(task);
        tracing::info!(
            event = LogEvent::QuestionsAnswered.as_str(),
            task = %task,
            number = %number,
            channel = "the bus, while the run goes",
            "the questions are answered"
        );
    }

    /// Clears unasked publications and watches both directories before a run starts, allowing publication during it.
    pub(super) async fn prepare_run_questions(&mut self, task: &TaskId) {
        self.sent_while_running.sent.retain(|(sent, _)| sent != task);
        let Ok((_, member)) = self.member_mut(task) else {
            return;
        };
        let Some(number) = super::start::next_number(&member) else {
            return;
        };
        let home = self.parts.store.home();
        if let Err(error) = super::question_files::clear_unasked_copy(home, task, number).await {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "a stale copy of the questions cannot be removed from the records"
            );
        }
        // The task's directory is made here too: a watch cannot be put on a directory that does not exist yet.
        let directory = home.task_dir(task);
        if let Err(source) = tokio::fs::create_dir_all(&directory).await {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                path = %directory.display(),
                error = %source,
                "the directory of the task cannot be made: the questions of the run are copied when it ends"
            );
        }
        if let Err(error) = super::question_files::ensure_records(home, task).await {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "the records of the questions cannot be made: the questions of the run are copied when it ends"
            );
        }
        self.watch_task(task);
    }

    /// Asks for the questions file to be opened in the editor of the human, when the configuration asks for it.
    fn open_in_editor(&self, task: &TaskId, path: &Path) {
        let Some(opens) = &self.parts.opens else {
            return;
        };
        if let Err(error) = opens.try_send(path.to_path_buf()) {
            // The human is told by the notification: a file that is not opened is where it was.
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                %error,
                "the questions file cannot be queued to be opened in the editor"
            );
        }
    }

    /// Starts watching the records of `task` for a save of its questions file, and its directory for a file the run
    /// wrote: a save there is never an answer, but it is noticed when the run answered its own questions.
    pub(super) fn watch_task(&mut self, task: &TaskId) {
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        if self.watched.contains(task) {
            return;
        }
        let home = self.parts.store.home();
        let records = home.records_dir(task);
        if let Err(error) = watcher.watch(&records) {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "a save of the questions file is not noticed: answer with `agent answer`"
            );
            return;
        }
        if let Err(error) = watcher.watch(&home.task_dir(task)) {
            // Roll back the first watch: a half-made pair would leak the records' watch, as nothing records it.
            if let Err(unwatch) = watcher.unwatch(&records) {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    error = %error_chain(&unwatch),
                    "the watch on the records of the questions cannot be let go after a failed watch"
                );
            }
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "a save of the questions file is not noticed: answer with `agent answer`"
            );
            return;
        }
        self.watched.insert(task.clone());
    }

    /// Stops watching the directories of `task`, whose questions are answered, and forgets the task's incomplete copy.
    fn unwatch_task(&mut self, task: &TaskId) {
        self.incomplete.remove(task);
        self.release_watch(task);
    }

    /// Lets go of the watches on the records and the task's directory, if the task holds them. A run that ends without
    /// questions calls it: nothing is waiting for a save then, and the watches would otherwise stay for the daemon's life.
    pub(super) fn release_watch(&mut self, task: &TaskId) {
        self.sent_while_running.sent.retain(|(sent, _)| sent != task);
        if !self.watched.remove(task) {
            return;
        }
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        let home = self.parts.store.home();
        for dir in [home.records_dir(task), home.task_dir(task)] {
            if let Err(error) = watcher.unwatch(&dir) {
                // The directory may be gone with the task: a watch that cannot be let go costs nothing.
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the watch on the questions file cannot be let go"
                );
            }
        }
    }

    /// Migrates all recorded legacy questions once at startup, including answered questions of queued tasks.
    /// Failed moves are logged and retain the original state path; rescans never migrate files.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn migrate_baseline_questions(&mut self) -> Result<(), OwnerError> {
        let home = self.parts.store.home();
        let baseline: Vec<(TaskId, NonZeroU32)> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let crew = team.crew().roster().into_iter().map(|(_, member)| member);
                crew.chain(team.reviewers().iter())
                    .flat_map(|member| {
                        let task_dir = home.task_dir(member.task());
                        member
                            .questions()
                            .iter()
                            .filter(|question| question.file().as_path().starts_with(&task_dir))
                            .map(|question| (member.task().clone(), question.number()))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        for (task, number) in baseline {
            self.move_baseline_question(&task, number).await?;
        }
        Ok(())
    }

    /// Watches the tasks that wait for answers, and looks at their files: after a start, the human may have saved the
    /// answers while the daemon was down; after a rescan, saves may have been missed.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn adopt_open_questions(&mut self) -> Result<(), OwnerError> {
        let open: Vec<Saved> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let crew = team.crew().roster().into_iter().map(|(_, member)| member);
                crew.chain(team.reviewers().iter())
                    .filter_map(|member| {
                        member.awaiting_answer().map(|question| Saved {
                            task: member.task().clone(),
                            number: question.number(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        for saved in open {
            self.watch_task(&saved.task);
            self.adopt_saved_file(saved).await?;
        }
        Ok(())
    }

    /// Moves one questions file of an earlier daemon, `number` of `task`, into the records and points the state at it.
    /// A file that cannot be moved is logged and the state keeps its file.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    async fn move_baseline_question(&mut self, task: &TaskId, number: NonZeroU32) -> Result<(), OwnerError> {
        let home = self.parts.store.home();
        if let Err(error) = super::question_files::move_to_records(home, task, number).await {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "the questions of an earlier version cannot be moved into the records: the answers are read from the old file"
            );
            return Ok(());
        }
        let records = home.questions_file(task, number);
        let Some(Ok(file)) = records.to_str().map(AbsolutePath::from_str) else {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                path = %records.display(),
                "the records of the questions have no usable path: the state keeps the old one"
            );
            return Ok(());
        };
        let (_, mut member) = self.member_mut(task)?;
        let relocated = member
            .relocate_question(number, file)
            .map_err(|source| OwnerError::Question {
                task: task.clone(),
                source,
            });
        relocated?;
        self.save().await
    }

    /// Takes up what the human saved in the questions file of `task` while its run still went: a save of a file whose run
    /// has not ended is not noticed (nothing is watched yet), so it is read once the run has ended with questions.
    ///
    /// A task that does not wait for answers is left alone. The watch starts also for a file that is already marked
    /// answered, so that a save that completes an incomplete one is noticed.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn adopt_answers_saved_during_the_run(&mut self, task: &TaskId) -> Result<(), OwnerError> {
        let Ok(open) = self.waiting_questions(task) else {
            return Ok(());
        };
        self.watch_task(task);
        let judged = self
            .adopt_file(
                Saved {
                    task: task.clone(),
                    number: open.number,
                },
                Window::SinceTheAsk,
            )
            .await?;
        self.note_judgement(task, open.number, judged);
        if judged == Judged::Settled {
            self.note_run_judged(task, &open).await;
        }
        Ok(())
    }

    // ---- the answers ----------------------------------------------------------------------------------------

    /// Takes the answers of the request: they are put in the file, and the task goes on with them. The answer is the
    /// refusal when they cannot be taken.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn answer_request(
        &mut self,
        client: &Client,
        request: AnswerRequest,
        source: impl Into<AnswerSource>,
    ) -> Result<Result<(Reply, Option<String>), Failure>, OwnerError> {
        let source = source.into();
        let decided_by = source.decided_by();
        let AnswerRequest { task, number, answers } = request;
        let open = match self.waiting_questions(&task) {
            Ok(open) => open,
            Err(failure) => return Ok(Err(failure)),
        };
        if open.number != number {
            return Ok(Err(Failure {
                kind: FailureKind::Conflict,
                message: format!(
                    "questions number {number} of task {task} are not the ones that wait for answers: those are number {}",
                    open.number
                ),
            }));
        }
        // Refused before the file is touched, so a refused supervisor answer leaves the questions and the state as they were.
        if let Some(refusal) = self.security_refusal(&open.located, &task, open.number, &decided_by) {
            return Ok(Err(Failure {
                kind: FailureKind::Refused,
                message: refusal.to_string(),
            }));
        }
        let loaded = match questions::read(&open.path).await {
            Ok(loaded) => loaded,
            Err(problem) => {
                return Ok(Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("cannot read the questions: {}", error_chain(&problem)),
                }));
            }
        };
        let mut supervisor_checks = match &decided_by {
            DecidedBy::Supervisor { .. } => self
                .parts
                .store
                .load_checks_record(&task)
                .await?
                .filter(|record| record.asked.as_ref().is_some_and(|asked| asked.number == number)),
            DecidedBy::Human | DecidedBy::Run { .. } => None,
        };
        // The daemon's outstanding record also identifies checks when their editable marker was removed.
        if matches!(decided_by, DecidedBy::Supervisor { .. })
            && (loaded.file.is_checks() || supervisor_checks.is_some())
            && let Some(refusal) = self.checks_refusal(&task, number, &decided_by).await?
        {
            return Ok(Err(Failure {
                kind: FailureKind::Refused,
                message: refusal.to_string(),
            }));
        }
        let answered = match questions::apply(&loaded.file, &answers) {
            Ok(answered) => answered,
            Err(refusal) => return Ok(Err(refusal.failure(&loaded.file))),
        };
        let (allowed, notice) =
            match self.prepare_supervisor_allowance(&task, supervisor_checks.as_ref(), &answered, &decided_by) {
                Ok(prepared) => prepared,
                Err(failure) => return Ok(Err(failure)),
            };
        // The file keeps the answers that were given, as the one place they are.
        if let Err(error) = replace_text_file(&open.path, &answered.render(), loaded.mode).await {
            return Ok(Err(Failure {
                kind: FailureKind::Internal,
                message: format!(
                    "cannot write the answers into the questions file: {}",
                    error_chain(&error)
                ),
            }));
        }
        let via = match client {
            Client::Cli | Client::Run { .. } => AnsweredVia::Command,
            Client::Dashboard { .. } => AnsweredVia::Dashboard,
        };
        if let Some(record) = supervisor_checks.as_mut()
            && let Some(asked) = record.asked.as_ref()
            && !allowed.is_empty()
        {
            let items = asked.items.clone();
            match record.basis.as_ref() {
                Some(basis) => {
                    let basis = basis.clone();
                    record.allow_on(&items, &allowed, &basis, decided_by.clone());
                }
                None => record.allow(&items, &allowed, decided_by.clone()),
            }
            self.parts.store.save_checks_record(&task, record).await?;
        }
        let split = self.record_answer(&task, &open, via, &answered, source).await?;
        if let Some(notification) = notice {
            self.notify(Timestamp::now(&self.parts.clock)?, &open.located, &task, notification);
        }
        Ok(Ok((Reply::Applied { tasks: vec![task] }, split)))
    }

    /// Resolves recorded allowance subjects and validates their notice before any answer is written.
    fn prepare_supervisor_allowance(
        &self,
        task: &TaskId,
        record: Option<&ChecksRecord>,
        answered: &agent_core::questions::QuestionsFile,
        decided_by: &DecidedBy,
    ) -> Result<(Vec<agent_core::decide::checks::Subject>, Option<Notification>), Failure> {
        let allowed = if let Some(asked) = record.and_then(|record| record.asked.as_ref()) {
            match crate::daemon::checks::grouped_decisions(&asked.subjects, answered) {
                Ok(decided) => decided.allowed,
                Err(error) => {
                    return Err(Failure {
                        kind: FailureKind::Invalid,
                        message: error.to_string(),
                    });
                }
            }
        } else {
            Vec::new()
        };
        let notice = if let Some(record) = record
            && !allowed.is_empty()
        {
            match self.supervisor_allowance_notice(task, record, &allowed, decided_by) {
                Ok(notice) => notice,
                Err(error) => {
                    return Err(Failure {
                        kind: FailureKind::Invalid,
                        message: format!(
                            "cannot prepare the supervisor allowance notice: {}",
                            error_chain(&error)
                        ),
                    });
                }
            }
        } else {
            None
        };
        Ok((allowed, notice))
    }

    /// Checks the daemon's recorded question evidence before a supervisor answers.
    ///
    /// # Errors
    /// [`OwnerError`] when the checks record cannot be read.
    async fn checks_refusal(
        &self,
        task: &TaskId,
        number: NonZeroU32,
        decided_by: &DecidedBy,
    ) -> Result<Option<Refusal>, OwnerError> {
        let DecidedBy::Supervisor { name } = decided_by else {
            return Ok(None);
        };
        let permission = self
            .parts
            .settings
            .config
            .supervisors()
            .get(name)
            .is_some_and(|supervisor| supervisor.checks == ChecksPermission::TestChanges);
        let record = self.parts.store.load_checks_record(task).await?;
        let permitted = record.as_ref().is_some_and(|record| {
            record.asked.as_ref().is_some_and(|asked| {
                let subjects: BTreeSet<_> = asked.subjects.iter().collect();
                let classified: BTreeSet<_> = record.question_issues.iter().map(|issue| &issue.subject).collect();
                asked.number == number
                    && !subjects.is_empty()
                    && subjects == classified
                    && record
                        .question_issues
                        .iter()
                        .all(|issue| issue.kind == ChecksQuestionKind::TestChanged)
            })
        });
        Ok((!permission || !permitted).then(|| Refusal::HumanOnly {
            reason: format!("question {number} of task {task} is a checks question"),
        }))
    }

    /// Prepares the complete catalog notice before a supervisor allowance can change the question.
    fn supervisor_allowance_notice(
        &self,
        task: &TaskId,
        record: &ChecksRecord,
        allowed: &[agent_core::decide::checks::Subject],
        decided_by: &DecidedBy,
    ) -> Result<Option<Notification>, OwnerError> {
        use agent_core::decide::checks::Subject;
        let DecidedBy::Supervisor { name } = decided_by else {
            return Ok(None);
        };
        let Some(asked) = record.asked.as_ref() else {
            return Ok(None);
        };
        let subjects = allowed
            .iter()
            .map(|subject| match subject {
                Subject::Path(path) => format!("`{path}`"),
                Subject::RemovedTest { name } => name.clone(),
                Subject::NoTests => "no tests".to_owned(),
                Subject::CodeBeforeRed => "code before RED".to_owned(),
                Subject::Commit { commit, path } => format!("`{commit}:{path}`"),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let rounds = self.rounds_of_tasks(std::slice::from_ref(task));
        let round = rounds.first().map_or(task.as_str(), |round| round.as_str());
        let items = asked
            .items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let values = Variables::new()
            .with("supervisor", name.as_str())?
            .with("subjects", subjects)?
            .with("round", round)?
            .with("item", items)?;
        let text = self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeSupervisorAllowed, &values)?;
        let (title, body) = text.split_once('\n').unwrap_or((&text, ""));
        // The body retains every subject even when the phone's title limit cuts the heading short.
        let title = match title.split_at_checked(title.floor_char_boundary(MAX_TITLE_BYTES)) {
            Some((head, _)) => head,
            None => title,
        };
        Notification::new(title, body.trim())
            .map(Some)
            .map_err(|source| OwnerError::SupervisorAllowanceNotice {
                task: task.clone(),
                source,
            })
    }

    /// The refusal of an answer to questions `number` of `task`, or `None` when `decided_by` may answer them.
    ///
    /// Only the human decides a security question: a supervisor's answer to one is refused with
    /// [`Refusal::HumanOnly`]. The typed refusal is returned so that a test can assert its variant.
    pub(super) fn security_refusal(
        &self,
        located: &Located,
        task: &TaskId,
        number: std::num::NonZeroU32,
        decided_by: &DecidedBy,
    ) -> Option<Refusal> {
        if !matches!(decided_by, DecidedBy::Supervisor { .. }) {
            return None;
        }
        self.security_question_item(&located.team, task, number)?;
        Some(Refusal::HumanOnly {
            reason: format!("question {number} of task {task} is a security question"),
        })
    }

    /// The questions `task` waits for answers to, or why there are none.
    fn waiting_questions(&self, task: &TaskId) -> Result<WaitingQuestions, Failure> {
        let found = self.parts.state.find_task(task).ok_or_else(|| Failure {
            kind: FailureKind::NotFound,
            message: format!("there is no task {task}"),
        })?;
        let Some(question) = found.member.awaiting_answer() else {
            return Err(Failure {
                kind: FailureKind::Conflict,
                message: not_waiting_message(task, found.member.status()),
            });
        };
        Ok(WaitingQuestions {
            located: Located {
                team: found.team.id().clone(),
                role: found.role,
                agent: found.member.agent().name().to_owned(),
            },
            number: question.number(),
            path: self.parts.store.home().questions_file(task, question.number()),
            asked_at: question.asked_at(),
        })
    }

    /// Acts on what the watch on the questions files reported: a save is read, and a rescan reads every open file.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn reported(&mut self, report: Report) -> Result<(), OwnerError> {
        match report {
            Report::Saved(saved) => self.adopt_saved_file(saved).await,
            Report::Rescan => self.adopt_open_questions().await,
        }
    }

    /// The human saved the questions file `saved`: when it is marked answered and complete, the task goes on with its
    /// answers; when it is marked and not complete, the human is told what is missing.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn adopt_saved_file(&mut self, saved: Saved) -> Result<(), OwnerError> {
        if self.waiting_questions(&saved.task).is_err() {
            // A task that runs: its run wrote a file, or the file was saved in the records of a copy already there.
            self.publish_running_question(&saved.task, saved.number).await;
            // An answer the human saved while the run goes reaches the run at once, not only when it ends.
            self.send_answered_during_run(&saved).await;
            return Ok(());
        }
        self.note_run_self_answer(&saved).await?;
        let window = self.window_of_a_save(&saved).await;
        let (task, number) = (saved.task.clone(), saved.number);
        let judged = self.adopt_file(saved, window).await?;
        self.note_judgement(&task, number, judged);
        Ok(())
    }

    /// Logs that the run of a task that waits for answers wrote answers in its own questions file. Those are never
    /// taken: the human answers the copy in the records, and the task goes on waiting. The run's file is read where the
    /// run wrote it; a run's file that was set aside when its questions were taken is not there to be read.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when the task has no run to name in the log.
    async fn note_run_self_answer(&self, saved: &Saved) -> Result<(), OwnerError> {
        let Ok(open) = self.waiting_questions(&saved.task) else {
            return Ok(());
        };
        if open.number != saved.number {
            return Ok(());
        }
        let run_file = self.parts.store.home().run_questions_file(&saved.task, saved.number);
        let Ok(loaded) = questions::read(&run_file).await else {
            // The run's file is read again when the run's own text is taken: a save that cannot be read is not judged.
            return Ok(());
        };
        let (_, self_answered) = super::question_files::without_run_answers(&loaded.text);
        if self_answered {
            self.log_run_self_answer(&saved.task, saved.number)?;
        }
        Ok(())
    }

    /// The same as [`Self::adopt_saved_file`], judging a checks file by the steps of `window`.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    async fn adopt_file(&mut self, saved: Saved, window: Window) -> Result<Judged, OwnerError> {
        let Ok(open) = self.waiting_questions(&saved.task) else {
            // A task that does not wait for answers: the save is the file's own change or a late one.
            return Ok(Judged::Settled);
        };
        if open.number != saved.number {
            return Ok(Judged::Settled);
        }
        let loaded = match questions::read(&open.path).await {
            Ok(loaded) => loaded,
            Err(problem) => {
                // Most likely a save in the middle of a write: the next event of the save comes with the whole file.
                let span = tracing::error_span!("task", team = %open.located.team, task = %saved.task);
                let _entered = span.enter();
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %saved.task,
                    error = %error_chain(&problem),
                    "the saved questions file cannot be read"
                );
                // The save was not looked at: the run that put the questions is not noted as judged.
                return Ok(Judged::NotLookedAt);
            }
        };
        match questions::judge(&loaded.file) {
            Judgement::NotYet => Ok(Judged::Settled),
            Judgement::MarkerWithoutStars => {
                {
                    let span = tracing::error_span!("task", team = %open.located.team, task = %saved.task);
                    let _entered = span.enter();
                    tracing::warn!(
                        event = LogEvent::QuestionsFileInvalid.as_str(),
                        task = %saved.task,
                        "the saved questions file ends with ANSWERED without its stars"
                    );
                }
                self.tell_about_save(&saved.task, &open, &SaveProblem::MarkerWithoutStars);
                Ok(Judged::Settled)
            }
            Judgement::Answered => {
                // A harness question file that a run of the team wrote is not answered by the human, whatever it says.
                if self
                    .needs_self_answer_check(&saved.task, open.number, &loaded.file)
                    .await
                {
                    match self.judge_saved_checks(&saved.task, &open, loaded.mode, window).await {
                        SaveJudged::Human => {}
                        SaveJudged::Refused => return Ok(Judged::Settled),
                        SaveJudged::Unreadable => return Ok(Judged::Unreadable),
                    }
                }
                self.record_answer(
                    &saved.task,
                    &open,
                    AnsweredVia::SavedFile,
                    &loaded.file,
                    AnswerSource::Human,
                )
                .await
                .map(|_| Judged::Settled)
            }
            Judgement::Incomplete { problems } => {
                let text = questions::describe(&loaded.file, &problems);
                {
                    let span = tracing::error_span!("task", team = %open.located.team, task = %saved.task);
                    let _entered = span.enter();
                    tracing::warn!(
                        event = LogEvent::QuestionsFileInvalid.as_str(),
                        task = %saved.task,
                        problems = %text,
                        "the saved questions file is incomplete"
                    );
                }
                self.tell_about_save(&saved.task, &open, &SaveProblem::Incomplete(text));
                Ok(Judged::Settled)
            }
        }
    }

    /// Whether a saved questions file must pass the self-answer check before adoption. Every saved file does (K1): a run
    /// of the team may write the copy whether or not the harness kept an asked copy, so the asked copy is no longer a
    /// reason to skip the check. The asked copy is still probed, and a failed probe is logged as before.
    async fn needs_self_answer_check(
        &self,
        task: &TaskId,
        number: std::num::NonZeroU32,
        file: &agent_core::questions::QuestionsFile,
    ) -> bool {
        if file.is_checks() {
            return true;
        }
        let asked = self.parts.store.home().questions_asked_file(task, number);
        if let Err(error) = tokio::fs::try_exists(&asked).await {
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                path = %asked.display(),
                error = %error,
                "cannot check whether the questions file has an asked copy; running the self-answer check"
            );
        }
        true
    }

    /// Tells the human what keeps the answers saved for `task` from being taken, unless the last save said the same.
    fn tell_about_save(&mut self, task: &TaskId, open: &WaitingQuestions, problem: &SaveProblem) {
        let told = problem.told();
        if self.incomplete.get(task) == Some(&told) {
            return;
        }
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    %error,
                    "the clock gives no time for a notification"
                );
                return;
            }
        };
        let context = match self.notice_context(task, now, None) {
            Ok(c) => c,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    %error,
                    "a notification about saved answers has no task context"
                );
                return;
            }
        };
        let made = match problem {
            SaveProblem::Incomplete(problems) => {
                questions::incomplete_notification(&self.parts.question_texts, &context, &open.path, problems)
                    .map_err(|error| error_chain(&error))
            }
            SaveProblem::MarkerWithoutStars => Notice::Unstarred {
                file: open.path.clone(),
            }
            .render(&self.parts.texts, &context)
            .map_err(|error| error_chain(&error)),
        };
        self.incomplete.insert(task.clone(), told);
        match made {
            Ok(notification) => self.notify(now, &open.located, task, notification),
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    %error,
                    "the notification about saved answers cannot be made"
                );
            }
        }
    }

    /// Keeps the refusal of the save of questions `number` of `task` when the history refused it, and forgets the refusal
    /// of those questions when the save was judged or its file cannot be read: a judged save is not judged again.
    fn note_judgement(&mut self, task: &TaskId, number: NonZeroU32, judged: Judged) {
        match judged {
            Judged::Unreadable => self.keep_refused(task, number),
            Judged::Settled | Judged::NotLookedAt => self.forget_refused(task, number),
        }
    }

    /// Forgets the refusal kept for questions `number` of `task`. A save of other questions, which the task does not wait
    /// for, leaves it: the refused answers of the questions the task waits for are still to be taken.
    fn forget_refused(&mut self, task: &TaskId, number: NonZeroU32) {
        if self
            .refused_saves
            .get(task)
            .is_some_and(|refused| refused.number == number)
        {
            self.refused_saves.remove(task);
        }
    }

    /// Remembers that the answers saved in questions `number` of `task` were refused because the history cannot be read,
    /// so that the owner judges them again on its ticks. The time of the first refusal is the one kept.
    fn keep_refused(&mut self, task: &TaskId, number: NonZeroU32) {
        if self
            .refused_saves
            .get(task)
            .is_some_and(|refused| refused.number == number)
        {
            return;
        }
        match Timestamp::now(&self.parts.clock) {
            Ok(since) => {
                self.refused_saves.insert(
                    task.clone(),
                    RefusedSave {
                        number,
                        since,
                        told: false,
                    },
                );
            }
            Err(error) => {
                tracing::warn!(task = %task, %error, "the clock gives no time for a refused save: its answers are not judged again");
            }
        }
    }

    /// Judges again every saved answer that was refused because the history could not be read, as a save is judged: a
    /// save that is taken or ruled out is forgotten, and one that is still refused is told to the human once it has
    /// waited for a while.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn judge_refused_saves(&mut self) -> Result<(), OwnerError> {
        let refused: Vec<(TaskId, NonZeroU32)> = self
            .refused_saves
            .iter()
            .map(|(task, refused)| (task.clone(), refused.number))
            .collect();
        for (task, number) in refused {
            let Ok(open) = self.waiting_questions(&task) else {
                self.refused_saves.remove(&task);
                continue;
            };
            if open.number != number {
                self.refused_saves.remove(&task);
                continue;
            }
            match tokio::fs::try_exists(&open.path).await {
                Ok(true) => {}
                Ok(false) => {
                    self.refused_saves.remove(&task);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(task = %task, error = %error, "the questions file cannot be looked at: its answers are judged on a later tick");
                    continue;
                }
            }
            let saved = Saved {
                task: task.clone(),
                number,
            };
            let window = self.window_of_a_save(&saved).await;
            let judged = self.adopt_file(saved, window).await?;
            self.note_judgement(&task, number, judged);
            if judged == Judged::Unreadable {
                self.tell_if_still_refused(&task, &open);
            }
        }
        Ok(())
    }

    /// Tells the human, once, that the answers of `open` are not taken yet, when they were refused for a while now.
    fn tell_if_still_refused(&mut self, task: &TaskId, open: &WaitingQuestions) {
        let Some(refused) = self.refused_saves.get(task).copied() else {
            return;
        };
        if refused.told {
            return;
        }
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    %error,
                    "the clock gives no time for a notification"
                );
                return;
            }
        };
        if (now.as_utc() - refused.since.as_utc()).whole_seconds() < TELL_NOT_TAKEN_AFTER_SECONDS {
            return;
        }
        let context = match self.notice_context(task, now, None) {
            Ok(context) => context,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    %error,
                    "a notification about answers not taken has no task context"
                );
                return;
            }
        };
        match questions::not_taken_notification(&self.parts.question_texts, &context, &open.path) {
            Ok(notification) => {
                if let Some(refused) = self.refused_saves.get_mut(task) {
                    refused.told = true;
                }
                self.notify(now, &open.located, task, notification);
            }
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the notification that answers are not taken cannot be made"
                );
            }
        }
    }

    /// What `task` does after its answered question `number`: a stage, acceptance or after-merge question keeps it
    /// waiting for that answer's settlement.
    fn answer_next(&self, task: &TaskId, number: NonZeroU32) -> AnswerNext {
        if self.stage_question_waits(task, number)
            || self.acceptance_question_waits(task, number)
            || self.after_merge_question_waits(task, number)
        {
            AnswerNext::WaitForStage
        } else {
            AnswerNext::GoOn
        }
    }

    /// Moves `task` after its answered question: a question that waits for a stage, an acceptance or an after-merge
    /// answer keeps the task waiting; any other question goes on with the next step of the task.
    fn move_after_question_answer(
        &mut self,
        task: &TaskId,
        open: &WaitingQuestions,
        file: &agent_core::questions::QuestionsFile,
        next: AnswerNext,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        if next == AnswerNext::WaitForStage {
            return self.wait_after_stage_answer(task, &open.located, events);
        }
        let (next, cause) = self.after_answer_with_cause(task, &open.located, open.number, file)?;
        self.move_after_answer(task, &open.located, next, cause, events)
    }

    /// Puts the chat of a member's answers on the outbox for the team's coordinator (#1223). A rendering failure keeps
    /// the answer and is only warned about. Only the human's answers are told: the chat says that the human answered,
    /// and a supervisor's, run's or tokenless legacy answer must not be attributed to the human (F-567, finding 11).
    fn tell_the_coordinator_of_member_answers(
        &mut self,
        task: &TaskId,
        open: &WaitingQuestions,
        file: &agent_core::questions::QuestionsFile,
        source: &AnswerSource,
    ) {
        if !matches!(source, AnswerSource::Human) {
            return;
        }
        let coordinator = self
            .parts
            .state
            .team(&open.located.team)
            .and_then(|found| found.crew().coordinator().map(|lead| (lead.agent().agent_name(), lead.status())));
        let Some(to) = member_answered_coordinator(open.located.role, file.is_checks(), coordinator) else {
            return;
        };
        match self.member_answered_text(task, open, file) {
            Ok(text) => self.outbox.push_back(Outbound {
                team: open.located.team.clone(),
                job: BusJob::Chat { to, text },
            }),
            Err(error) => tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                error = %error_chain(&error),
                "the chat of the answers of a member cannot be made for the coordinator"
            ),
        }
    }

    /// Renders [`TeamPrompt::MemberAnswered`] with the member, the task, the number and the verdicts of `file`, or
    /// [`MemberAnsweredError`] when the answers cannot be expanded or the text cannot be rendered.
    fn member_answered_text(
        &self,
        task: &TaskId,
        open: &WaitingQuestions,
        file: &agent_core::questions::QuestionsFile,
    ) -> Result<String, MemberAnsweredError> {
        let answers = questions::expanded_answers(file, &self.parts.question_texts)?;
        Ok(self.parts.team_texts.render(
            TeamPrompt::MemberAnswered,
            &Variables::new()
                .with("member", open.located.agent.as_str())?
                .with("task", task.as_str())?
                .with("number", open.number.to_string())?
                .with("answers", quoted_as_data(&answers))?,
        )?)
    }

    /// Records the answer to `open` through `via` and queues the task, which goes on with the answers.
    async fn record_answer(
        &mut self,
        task: &TaskId,
        open: &WaitingQuestions,
        via: AnsweredVia,
        file: &agent_core::questions::QuestionsFile,
        source: impl Into<AnswerSource>,
    ) -> Result<Option<String>, OwnerError> {
        let source = source.into();
        let decided_by = source.decided_by();
        let decision = {
            let team = self
                .parts
                .state
                .team(&open.located.team)
                .ok_or_else(|| OwnerError::LostTeam {
                    team: open.located.team.clone(),
                })?;
            splits::prepare(team, open.located.role, file)
        };
        if let Some(plan) = decision.plan {
            self.parts
                .state
                .team_mut(&open.located.team)
                .ok_or_else(|| OwnerError::LostTeam {
                    team: open.located.team.clone(),
                })?
                .activate_split(plan.with_approval(agent_core::state::split::SplitApproval::Human))?;
        }
        if let Some(acknowledgement) = &decision.acknowledgement {
            tracing::info!(event = LogEvent::QuestionsAnswered.as_str(), task = %task, %acknowledgement, "the split answer was interpreted");
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        {
            let (_, mut member) = self.member_mut(task)?;
            member
                .answer_question(open.number, now, via, super::history::recorded_decider(&decided_by))
                .map_err(|source| OwnerError::Question {
                    task: task.clone(),
                    source,
                })?;
        }
        events.push(EventKind::QuestionAnswered {
            team: open.located.team.clone(),
            task: task.clone(),
            number: open.number,
            via,
        });
        let security_item = self.security_question_item(&open.located.team, task, open.number);
        let acceptance_question = self.acceptance_question_waits(task, open.number);
        let next = self.answer_next(task, open.number);
        let applied = self.apply_plan_answer(task, open.number, file)?;
        let settled_done = matches!(applied, PlanApplied::GoOn { done: true });
        if settled_done {
            self.settle_plan_answer_done(task, &open.located, &mut events)?;
        } else {
            self.move_after_question_answer(task, open, file, next, &mut events)?;
        }
        self.unwatch_task(task);
        self.commit(task, &open.located, now, events, None).await?;
        self.settle_question_answer(task, open, file, acceptance_question)
            .await?;
        if let Some(id) = security_item {
            self.send_back_refused_check(&open.located, id, now).await?;
        }
        if settled_done {
            self.notify_plan_answer_settled_done(task, &open.located).await?;
        }
        // The file keeps the answers: what the human answered, whole, is what it says now.
        if let Some(text) = self
            .questions_text(
                now,
                &open.located.team,
                task,
                &open.path,
                agent_core::history::EventKind::QuestionAnswered,
            )
            .await
        {
            self.record_event_at(
                now,
                &open.located.team,
                self.rounds_of_tasks(std::slice::from_ref(task)),
                HistoryEvent::QuestionAnswered {
                    task: task.clone(),
                    number: open.number,
                    text,
                    via,
                    by: super::history::recorded_decider(&decided_by),
                },
            );
        }
        let channel = match via {
            AnsweredVia::Command => "agent answer",
            AnsweredVia::SavedFile => "a saved file",
            AnsweredVia::Dashboard => "the dashboard",
        };
        tracing::info!(
            event = LogEvent::QuestionsAnswered.as_str(),
            task = %task,
            number = %open.number,
            channel,
            "the questions are answered"
        );
        // The coordinator of the team is told with the answers, or it asks the human what its member was told again
        // (#1223); a chat that cannot be made keeps the answer and is warned about for the human.
        self.tell_the_coordinator_of_member_answers(task, open, file, &source);
        self.look_at(&open.located.team);
        Ok(decision.acknowledgement)
    }

    /// Applies the answer to a stage or acceptance question of `task` after its state was committed.
    async fn settle_question_answer(
        &mut self,
        task: &TaskId,
        open: &WaitingQuestions,
        file: &agent_core::questions::QuestionsFile,
        acceptance: bool,
    ) -> Result<(), OwnerError> {
        self.settle_stage_answer(&open.located, task, open.number, file).await?;
        self.settle_after_merge_answer(task, open.number, file).await?;
        if acceptance {
            self.settle_acceptance_answer(task, open.number, file).await?;
        }
        Ok(())
    }

    /// Moves `task` to the state the answer asks for; a member already in that state (stopped for its overdue round, then
    /// answered b) stays where it is.
    fn move_after_answer(
        &mut self,
        task: &TaskId,
        located: &Located,
        next: TaskStatus,
        cause: Option<agent_core::state::IdleCause>,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        let unchanged = self
            .parts
            .state
            .find_task(task)
            .is_some_and(|found| found.member.status() == next && found.member.idle() == cause);
        if unchanged {
            return Ok(());
        }
        match cause {
            Some(cause) => self.move_idle(task, &located.team, next, cause, events),
            None => self.move_to(task, &located.team, next, events),
        }
    }

    /// Moves a task whose plan question was answered `a)` directly to its post-`DONE` status without starting a CLI.
    fn settle_plan_answer_done(
        &mut self,
        task: &TaskId,
        located: &Located,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        let status =
            match self.solo_waits_for_its_items(located.role, &located.team, Settled::Status(after_done(located.role)))
            {
                Settled::Status(status) => status,
                Settled::Failed(_)
                | Settled::Questions
                | Settled::Paused(_)
                | Settled::Hung
                | Settled::TurnLimit
                | Settled::NoStatus { .. } => after_done(located.role),
            };
        // `Questions` transitions only through `Queued -> Running -> <status>` without starting a CLI.
        self.move_to(task, &located.team, TaskStatus::Queued, events)?;
        self.move_to(task, &located.team, TaskStatus::Running, events)?;
        let cause = (status == TaskStatus::Waiting && located.role == agent_core::kinds::Role::Solo)
            .then_some(agent_core::state::IdleCause::ItemInFlight);
        self.move_maybe_idle(task, &located.team, status, cause, events)?;
        log_decision("plan_answer_settles_done", &task.as_str(), &format!("{status:?}"));
        Ok(())
    }

    /// Runs the post-`DONE` follow-up (`after_run`) after committing a plan question settled directly as `DONE`.
    async fn notify_plan_answer_settled_done(&mut self, task: &TaskId, located: &Located) -> Result<(), OwnerError> {
        let message = match self.last_final_message(task).await {
            Ok(message) => message.map(|last| last.text),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "what the task's last run said cannot be read after settling its plan question"
                );
                None
            }
        };
        let done = RunEnd::Reported {
            outcome: RunOutcome::Done,
        };
        let tip = if self.would_queue_member_finished(task, located, &done, message.as_deref())? {
            self.member_branch_tip(task, located).await
        } else {
            None
        };
        self.after_run_with_tip(task, located, &done, message.as_deref(), tip)
    }
}

#[cfg(test)]
mod tests;

/// What keeps the answers that the human saved from being taken.
#[derive(Debug)]
enum SaveProblem {
    /// The file is marked answered, but some questions cannot be answered: the list of [`questions::describe`].
    Incomplete(String),
    /// The last line is the marker's word without its stars, so the file is not marked answered.
    MarkerWithoutStars,
}

impl SaveProblem {
    /// What the human is told about, to compare with the last save: a list of problems always starts with `- `, so it
    /// never equals the words for a marker without stars.
    fn told(&self) -> String {
        match self {
            Self::Incomplete(problems) => problems.clone(),
            Self::MarkerWithoutStars => "the marker without its stars".to_owned(),
        }
    }
}

/// What a task does after its question is answered: a question that waits for a stage, an acceptance or an after-merge
/// answer keeps the task waiting for that answer, and any other question goes on with the task's next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnswerNext {
    /// The task waits for the stage-check answer that the question's settlement starts.
    WaitForStage,
    /// The task goes on with its next step.
    GoOn,
}
