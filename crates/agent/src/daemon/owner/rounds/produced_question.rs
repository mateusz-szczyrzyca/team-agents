//! Post-merge produced task list questions: check at merge commit, ask lead, settle answer, hold team open, recover.

use std::num::NonZeroU32;

use agent_core::decide::produced_list::{ProducedListAnswer as Ans, produced_list_answer};
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::repo_path::RepoPath;
use agent_core::state::{
    BrokenProducedListState as Broken, CommitId, MergeReceipt, PrNumber, ProducedListOutcome as Outcome,
    ProducedListQuestion, ProducedListQuestionState as Valid, Question, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_core::task_list::{ProducedList, TaskList, check_like_run};
use agent_runtime::git::{CommitIdentity, Revision};
use agent_runtime::process::error_chain;

use super::{Lead, Owner, OwnerError};
use crate::daemon::owner::{Asked, QuestionOrigin, start::next_number};
use crate::daemon::questions::{self, Judgement};

/// Option text shared by valid and broken produced-list questions.
const DISMISS_OPTION: &str = "b) Do not start it; the list stays in the repository.";
/// Null OID stored when a merge receipt does not report a merge commit.
const UNKNOWN_COMMIT: &str = "0000000000000000000000000000000000000000";
/// Placeholder relative path stored when an item's `Produces:` line cannot be parsed.
const UNKNOWN_PATH: &str = "unknown";

/// Whether `o` is waiting for the human's answer.
fn is_waiting(o: &Outcome) -> bool {
    match o {
        Outcome::Valid { state, .. } => *state == Valid::Waiting,
        Outcome::Broken { state, .. } => *state == Broken::Waiting,
    }
}

/// Whether `o` is deferred until the lead can take it.
fn is_deferred(o: &Outcome) -> bool {
    match o {
        Outcome::Valid { state, .. } => *state == Valid::Deferred,
        Outcome::Broken { state, .. } => *state == Broken::Deferred,
    }
}

/// Builds a deferred broken outcome with `error`.
fn broken(error: String) -> Outcome {
    Outcome::Broken {
        error,
        state: Broken::Deferred,
    }
}

/// Formats the short description, features, and item titles of a validated produced task list.
fn format_valid_details(text: &str) -> String {
    let list = match TaskList::parse(text) {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), %error, "cannot parse produced list for display");
            return "Produced task list.".to_owned();
        }
    };
    let mut lines = Vec::new();
    let desc = list.display_short_desc();
    if !desc.is_empty() {
        lines.push(desc);
    }
    if !list.features().is_empty() && !lines.is_empty() {
        lines.push(String::new());
    }
    for f in list.features() {
        lines.push(format!("{}. {}", f.number, f.title));
        lines.extend(f.items.iter().map(|i| format!("  - {} {}", i.id, i.title)));
    }
    lines.join("\n")
}

/// Applies `answer` to a waiting `outcome`, returning `true` when the state changed.
fn apply_answer(outcome: &mut Outcome, answer: Ans) -> bool {
    match outcome {
        Outcome::Valid { recommended, state, .. } if *state == Valid::Waiting => {
            *state = match answer {
                Ans::Recommended => Valid::Start {
                    agents: recommended.clone(),
                },
                Ans::Run(agents) => Valid::Start { agents },
                Ans::Dismiss => Valid::Dismissed,
            };
            true
        }
        Outcome::Broken { state, .. } if *state == Broken::Waiting && answer == Ans::Dismiss => {
            *state = Broken::Dismissed;
            true
        }
        Outcome::Valid { .. } | Outcome::Broken { .. } => false,
    }
}

impl Owner {
    /// The produced-list question `number` of `task` that waits for the human's answer.
    fn waiting_produced_list(&self, task: &TaskId, number: NonZeroU32) -> Option<&ProducedListQuestion> {
        let qs = self.watch.produced_list_questions.get(task)?;
        qs.iter().find(|q| q.number == number && is_waiting(&q.outcome))
    }

    /// Whether question `number` of `task` is a produced-list question waiting for the human's answer.
    pub(in crate::daemon::owner) fn produced_list_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.waiting_produced_list(task, number).is_some()
    }

    /// Whether `team` must stay open for an open produced-list question (deferred or waiting for the human's answer).
    pub(in crate::daemon::owner) fn produced_list_question_open(&self, team: &TeamId) -> bool {
        let open = |q: &ProducedListQuestion| q.team == *team && (is_deferred(&q.outcome) || is_waiting(&q.outcome));
        self.watch.produced_list_questions.values().flatten().any(open)
    }

    /// Reads and validates `p` at `commit`, returning the validated list text or a human-readable error.
    async fn read_produced_at_commit(
        &self,
        lead: &Lead,
        commit: &CommitId,
        p: &ProducedList,
    ) -> Result<String, String> {
        let path = p.as_str();
        let Some(source) = self.checkout_of_repo(&lead.repo).await else {
            return Err(format!("cannot read `{path}` at {commit}: no repository checkout"));
        };
        if !self.ensure_commit_available(lead, commit).await {
            return Err(format!("cannot fetch merge commit {commit} to read `{path}`"));
        }
        let id = CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, id);
        let content = git
            .file_at(&Revision::Commit(commit.clone()), p.path())
            .await
            .map_err(|e| format!("cannot read `{path}` at {commit}: {}", error_chain(&e)))?
            .ok_or_else(|| format!("produced task list `{path}` is missing at merge commit {commit}"))?;
        check_like_run(&content)
            .map_err(|e| format!("`agent run` refuses `{path}` at {commit}:\n{}", error_chain(&e)))?;
        Ok(content)
    }

    /// Records produced-list questions for merged `items` of `pr` and asks the first deferred one if the lead can take it.
    pub(super) async fn record_produced_list_questions(
        &mut self,
        team: &TeamId,
        pr: PrNumber,
        items: &[ItemId],
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.team(team) else {
            return Ok(());
        };
        let declared: Vec<_> = items
            .iter()
            .filter_map(|&id| match found.task_list().list().produced(id) {
                Ok(None) => None,
                Ok(Some(p)) => Some((id, Ok(p))),
                Err(e) => Some((id, Err(format!("invalid Produces: line: {e}")))),
            })
            .collect();
        if declared.is_empty() {
            return Ok(());
        }
        let rec = super::follow_up::team_roster_agents(found);
        let receipt_commit = receipt.and_then(|r| r.commit.clone());
        let commit = match receipt_commit.as_ref() {
            Some(c) => c.clone(),
            None => match CommitId::try_from(UNKNOWN_COMMIT.to_owned()) {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!(event = LogEvent::DaemonTaskFailed.as_str(), %e, "invalid null commit");
                    return Ok(());
                }
            },
        };
        let lead = self.lead_of(team)?;
        let mut qs = self.produced_list_of(&lead.task);
        let mut changed = false;
        for (item, entry) in declared {
            if qs.iter().any(|e| e.item == item && e.pr == pr && e.commit == commit) {
                continue;
            }
            let path = match &entry {
                Ok(p) => p.path().clone(),
                Err(_) => match RepoPath::try_from(UNKNOWN_PATH.to_owned()) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::error!(event = LogEvent::DaemonTaskFailed.as_str(), %e, "invalid fallback path");
                        continue;
                    }
                },
            };
            let outcome = match (entry, receipt_commit.as_ref()) {
                (Err(e), _) => broken(e),
                (Ok(_), None) => broken("merge receipt did not report a merge commit; list could not be read".into()),
                (Ok(p), Some(c)) => match self.read_produced_at_commit(&lead, c, &p).await {
                    Ok(text) => match &rec {
                        Ok(a) => Outcome::Valid {
                            text,
                            recommended: a.clone(),
                            state: Valid::Deferred,
                        },
                        Err(e) => broken(format!("cannot build recommended agents: {e}")),
                    },
                    Err(e) => broken(e),
                },
            };
            qs.push(ProducedListQuestion {
                number: NonZeroU32::MIN,
                team: team.clone(),
                item,
                pr,
                commit: commit.clone(),
                path,
                outcome,
            });
            changed = true;
        }
        if changed {
            self.put_produced_list(&lead.task, qs).await?;
        }
        self.ask_deferred_produced_list(&lead.task).await
    }

    /// Renders `q` through `TeamPrompt::NoticeProducedListQuestion`.
    fn render_produced_list_question(&self, task: &TaskId, q: &ProducedListQuestion) -> Result<String, OwnerError> {
        let (details, options, rec) = match &q.outcome {
            Outcome::Valid { text, recommended, .. } => {
                let agents: Vec<_> = recommended.as_slice().iter().map(AgentName::as_str).collect();
                let agents = agents.join(" ");
                let opts = format!(
                    "a) Start it with the recommended agents ({agents}).\nrun: <agent> ... — Start it with these agents instead.\n{DISMISS_OPTION}"
                );
                let rec = format!("a) — start the produced task list with the recommended agents ({agents}).");
                (format_valid_details(text), opts, rec)
            }
            Outcome::Broken { error, .. } => (
                format!("The produced task list could not be checked or failed its check:\n\n{error}"),
                DISMISS_OPTION.to_owned(),
                "b) — the produced task list could not be verified at the merge commit.".to_owned(),
            ),
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("item", q.item.to_string())?
            .with("pr", q.pr.to_string())?
            .with("team", q.team.as_str())?
            .with("path", q.path.as_str())?
            .with("details", details)?
            .with("options", options)?
            .with("recommended", rec)?;
        let rendered = self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeProducedListQuestion, &values)?;
        Ok(rendered)
    }

    /// Asks the first deferred produced-list question of `task` when the lead is at rest and has no other question open.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list(
        &mut self,
        task: &TaskId,
    ) -> Result<(), OwnerError> {
        let map = &self.watch.produced_list_questions;
        let next = map
            .get(task)
            .filter(|l| !l.iter().any(|q| is_waiting(&q.outcome)))
            .and_then(|l| l.iter().find(|q| is_deferred(&q.outcome)).cloned());
        let Some(mut q) = next else {
            return Ok(());
        };
        let st = self.parts.state.find_task(task).map(|f| f.member.status());
        if !matches!(st, Some(TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued))
            || self.open_acceptance_question(task).is_some()
            || self.lead_is_busy(task)
        {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let text = self.render_produced_list_question(task, &q)?;
        self.write_question_rendered(task, &text, number, now).await?;
        q.number = number;
        match &mut q.outcome {
            Outcome::Valid { state, .. } => *state = Valid::Waiting,
            Outcome::Broken { state, .. } => *state = Broken::Waiting,
        }
        self.replace_produced_list(task, q.clone()).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let asked = self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?;
        let (status, notice) = match asked {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                let mut rem = self.produced_list_of(task);
                rem.retain(|e| !(e.item == q.item && e.pr == q.pr && e.commit == q.commit));
                self.put_produced_list(task, rem).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        let current = self.member_mut(task)?.1.status();
        if current == TaskStatus::Queued {
            self.move_to(task, &q.team, TaskStatus::Running, &mut events)?;
        }
        self.move_to(task, &q.team, status, &mut events)?;
        self.commit(task, &located, now, events, notice).await
    }

    /// Asks deferred produced-list questions of every lead of `team` that can take one now.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list_for_team(
        &mut self,
        team: &TeamId,
    ) -> Result<(), OwnerError> {
        let mut tasks = Vec::new();
        for (t, qs) in &self.watch.produced_list_questions {
            if qs.iter().any(|q| q.team == *team) {
                tasks.push(t.clone());
            }
        }
        for task in tasks {
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }

    /// Applies the human's answer `file` to produced-list question `number` of `task`.
    pub(in crate::daemon::owner) async fn settle_produced_list_answer(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let Some(mut question) = self.waiting_produced_list(task, number).cloned() else {
            return Ok(());
        };
        let answer = match file.entries().first().and_then(Entry::verdict) {
            Some(Verdict::Own(own)) => produced_list_answer(own.as_str()),
            Some(Verdict::Accept) | None => None,
        };
        if let Some(answer) = answer
            && apply_answer(&mut question.outcome, answer)
        {
            self.replace_produced_list(task, question).await?;
            return self.ask_deferred_produced_list(task).await;
        }
        Ok(())
    }

    /// Clones the in-memory produced-list questions of `task`.
    fn produced_list_of(&self, task: &TaskId) -> Vec<ProducedListQuestion> {
        let map = &self.watch.produced_list_questions;
        map.get(task).cloned().unwrap_or_default()
    }

    /// Replaces the question matching `q`'s `(item, pr, commit)` in the sidecar of `task`.
    async fn replace_produced_list(&mut self, task: &TaskId, q: ProducedListQuestion) -> Result<(), OwnerError> {
        let mut qs = self.produced_list_of(task);
        for e in &mut qs {
            if e.item == q.item && e.pr == q.pr && e.commit == q.commit {
                *e = q.clone();
            }
        }
        self.put_produced_list(task, qs).await
    }

    /// Writes `qs` as `produced-lists.json` of `task` and keeps them in memory; an empty list removes it.
    async fn put_produced_list(&mut self, task: &TaskId, qs: Vec<ProducedListQuestion>) -> Result<(), OwnerError> {
        self.parts.store.save_produced_list_questions(task, &qs).await?;
        if qs.is_empty() {
            self.watch.produced_list_questions.remove(task);
        } else {
            self.watch.produced_list_questions.insert(task.clone(), qs);
        }
        Ok(())
    }

    /// Recovers produced-list questions from `produced-lists.json` after a daemon restart.
    pub(in crate::daemon::owner) async fn recover_produced_list_questions(&mut self) -> Result<(), OwnerError> {
        let mut tasks = Vec::new();
        for t in self.parts.state.teams() {
            tasks.extend(t.crew().roster().into_iter().map(|(_, m)| m.task().clone()));
        }
        for task in tasks {
            let qs = self.parts.store.load_produced_list_questions(&task).await?;
            if qs.is_empty() {
                continue;
            }
            self.watch.produced_list_questions.insert(task.clone(), qs.clone());
            for mut q in qs.into_iter().filter(|q| is_waiting(&q.outcome)) {
                let open = self
                    .parts
                    .state
                    .find_task(&task)
                    .and_then(|f| f.member.questions().iter().find(|a| a.number() == q.number))
                    .map(Question::is_open);
                match open {
                    None => {
                        q.number = NonZeroU32::MIN;
                        match &mut q.outcome {
                            Outcome::Valid { state, .. } => *state = Valid::Deferred,
                            Outcome::Broken { state, .. } => *state = Broken::Deferred,
                        }
                        self.replace_produced_list(&task, q).await?;
                    }
                    Some(true) => {}
                    Some(false) => {
                        let path = self.parts.store.home().questions_file(&task, q.number);
                        match questions::read(&path).await {
                            Ok(l) if matches!(questions::judge(&l.file), Judgement::Answered) => {
                                self.settle_produced_list_answer(&task, q.number, &l.file).await?;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), %task, error = %error_chain(&e), "produced-list file unreadable");
                            }
                        }
                    }
                }
            }
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }
}
