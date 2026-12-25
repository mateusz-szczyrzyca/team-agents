//! The verdict of a security checker's run: what its report decides for the approved item, and the human's answer to
//! the question it leaves.

use std::num::NonZeroU32;

use agent_core::config::ModelName;
use agent_core::decide::round::RoundPolicy;
use agent_core::decide::security::answer_allows;
use agent_core::ids::InvestigatorName;
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::notice_status::NoticeStatus;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::questions::QuestionsFile;
use agent_core::review_findings::{Finding, Report, Severity};
use agent_core::security_verdict::{self, SecurityFinding, SecurityReport, SecurityReportProblem, SecurityVerdict};
use agent_core::state::{
    IdleCause, ItemPhase, ItemProgress, PullRequest, Review, ReviewOutcome, SecurityCheckState, SecurityState,
    StopCause, Timestamp,
};
use agent_core::status::{ItemStatus, ReviewVerdict, TaskStatus};
use agent_runtime::process::error_chain;

use super::super::super::{Located, Owner, OwnerError};
use super::super::{Look, PublishError, Pulls};
use crate::daemon::merge::count;
use crate::daemon::owner::rounds::AutopilotNotice;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::team::Why;

/// The pass a security checker's report is kept under: the number of review passes the item completed before the pass
/// this report asks for, which is the pass the lead's fix-pass prompt reads.
pub(super) fn report_pass(progress: &ItemProgress) -> u32 {
    count(progress.completed_review_passes())
}

/// How many correction runs an unreadable report gets before the human is asked: one.
const SECURITY_CORRECTIONS: u32 = 1;

/// What came of sending an approved item back to fix its security checker's findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SendBack {
    /// The item went back to its team as a new fix pass.
    Started,
    /// The fix-pass limit is reached.
    Limit,
    /// No member of the team can fix the item.
    NoMember,
}

impl Owner {
    /// Takes the final message of the security checker `task` whose run ended with `STATUS: DONE`: the verdict is saved,
    /// recorded on the item and acted on. A report that cannot be read is put to the human as a question.
    ///
    /// # Errors
    /// [`OwnerError`] when the state or a file of the home cannot be written.
    pub(in crate::daemon::owner) async fn security_ended(
        &mut self,
        task: &TaskId,
        located: &Located,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        // Without GitHub there are no texts of the pull requests, and the verdict waits for a run that has them.
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let Some((id, pr, check)) = self.running_check(&located.team, task) else {
            return Ok(());
        };
        let now = Timestamp::now(&self.parts.clock).map_err(OwnerError::from)?;
        let pass = self
            .parts
            .state
            .team(&located.team)
            .and_then(|team| team.item(id))
            .map(report_pass)
            .ok_or_else(|| OwnerError::LostItem {
                team: located.team.clone(),
                item: id,
            })?;
        let parsed = match message {
            Some(text) => {
                self.read_report(&pulls, located, (&pr, &check, pass), task, text)
                    .await?
            }
            None => Err(SecurityReportProblem::Missing),
        };
        match parsed {
            Ok(SecurityReport {
                verdict: SecurityVerdict::Pass,
                ..
            }) => self.settle(located, id, &check, SecurityState::Passed, "pass", 0).await,
            Ok(SecurityReport {
                verdict: SecurityVerdict::Block,
                findings,
            }) => {
                let reason = format!("{} finding(s); the change is not merged as it is", findings.len());
                self.settle(located, id, &check, SecurityState::Blocked, "block", findings.len())
                    .await?;
                let asking = match self.send_back_for_security(located, id, &check, &pr, &findings, now)? {
                    SendBack::Started => {
                        let look = self.fixing_look(located, id)?;
                        self.finish_look(&located.team, look).await?;
                        return self.notify_security(&pulls, located, &pr, task, &reason, now);
                    }
                    // No fix pass can start (the limit is reached, or no member can fix): the human decides, as for a
                    // reviewer's request for changes at the limit. Answer `a` merges; any other answer renews the
                    // fix-pass allowance and starts the pass when one is configured.
                    SendBack::Limit => format!(
                        "the checker blocks the change with {} finding(s), and the fix-pass limit is reached",
                        findings.len()
                    ),
                    SendBack::NoMember => format!(
                        "the checker blocks the change with {} finding(s), and no member of the team can fix it",
                        findings.len()
                    ),
                };
                let asked = Asking {
                    id,
                    pr: &pr,
                    check: &check,
                    answer: "BLOCK",
                    reason: &asking,
                };
                self.ask_security_question(&pulls, located, asked, now).await
            }
            Ok(SecurityReport {
                verdict: SecurityVerdict::AskHuman,
                findings,
            }) => {
                self.log_ended(located, id, &check, "ask_human", findings.len())?;
                let asked = Asking {
                    id,
                    pr: &pr,
                    check: &check,
                    answer: "ASK HUMAN",
                    reason: "the checker asks the human",
                };
                self.ask_security_question(&pulls, located, asked, now).await
            }
            Err(problem) => {
                let detail = error_chain(&problem);
                let count = self.watch.bounces.entry(task.clone()).or_insert(0);
                *count = count.saturating_add(1);
                if *count <= SECURITY_CORRECTIONS {
                    let mut look = Look::default();
                    self.release(task, Why::SecurityReport(detail), &mut look)?;
                    return self.finish_look(&located.team, look).await;
                }
                let reason = format!("its report cannot be read: {detail}");
                self.log_ended(located, id, &check, "unreadable", 0)?;
                let asked = Asking {
                    id,
                    pr: &pr,
                    check: &check,
                    answer: "ASK HUMAN",
                    reason: &reason,
                };
                self.ask_security_question(&pulls, located, asked, now).await
            }
        }
    }

    /// Saves the report `text` of the checker `task` under the item's pass and reads its verdict. A readable verdict ends
    /// the checker's corrections (a later unreadable report of a reused checker gets its own correction), and the report
    /// is posted on the pull request as a security review.
    ///
    /// # Errors
    /// [`OwnerError`] when the report cannot be saved.
    async fn read_report(
        &mut self,
        pulls: &Pulls,
        located: &Located,
        (pr, check, pass): (&PullRequest, &SecurityCheckState, u32),
        task: &TaskId,
        text: &str,
    ) -> Result<Result<SecurityReport, SecurityReportProblem>, OwnerError> {
        self.parts.store.save_review_report(task, pr.number, pass, text).await?;
        let parsed = security_verdict::parse(text);
        if let Ok(report) = &parsed {
            self.watch.bounces.remove(task);
            self.post_security_review(pulls, located, pr, check, report.verdict, text)
                .await;
        }
        Ok(parsed)
    }

    /// Posts the checker's report on the pull request as a security review, apart from the reviewers' reviews. Posting is
    /// a side effect: when GitHub or the lead's worktree fails, it is logged, and the verdict counts all the same.
    async fn post_security_review(
        &mut self,
        pulls: &Pulls,
        located: &Located,
        pr: &PullRequest,
        check: &SecurityCheckState,
        verdict: SecurityVerdict,
        report: &str,
    ) {
        if let Err(error) = self
            .try_post_security_review(pulls, located, pr, check, verdict, report)
            .await
        {
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                team = %located.team,
                pr = %pr.number,
                error = %error_chain(&error),
                "a security review cannot be posted on the pull request: its verdict counts and its report is kept"
            );
        }
    }

    /// See [`Owner::post_security_review`].
    async fn try_post_security_review(
        &mut self,
        pulls: &Pulls,
        located: &Located,
        pr: &PullRequest,
        check: &SecurityCheckState,
        verdict: SecurityVerdict,
        report: &str,
    ) -> Result<(), PublishError> {
        let lead = self.lead_of(&located.team)?;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let github = self.github_for(pulls, &lead.repo, &git).await?;
        let checker = check.agent.as_ref().map_or("", |agent| agent.as_str());
        let client = checker
            .parse::<InvestigatorName>()
            .ok()
            .and_then(|name| self.parts.settings.config.investigator(&name))
            .map_or_else(String::new, |inv| {
                crate::daemon::notice::client_label(Some(inv.cli), inv.model.as_ref().map(ModelName::as_str))
            });
        let (prompt, status) = match verdict {
            SecurityVerdict::Pass => (AutopilotPrompt::SecurityVerdictPass, NoticeStatus::Done),
            SecurityVerdict::Block => (AutopilotPrompt::SecurityVerdictBlock, NoticeStatus::Failed),
            SecurityVerdict::AskHuman => (AutopilotPrompt::SecurityVerdictAskHuman, NoticeStatus::Decision),
        };
        let verdict_line = pulls
            .texts
            .render(prompt, &Variables::new().with("icon", status.icon())?)?;
        let body = pulls.texts.render(
            AutopilotPrompt::SecurityReviewComment,
            &Variables::new()
                .with("checker", checker)?
                .with("client", &client)?
                .with("verdict", verdict_line.trim_end())?
                .with("commit", check.tip.as_str())?
                .with("report", without_status_line(report).trim_end())?,
        )?;
        let body = self.link_commits(&lead.repo, &git, &check.tip, &body).await;
        github.post_comment(pr.number, body.trim_end()).await?;
        Ok(())
    }

    /// The item of `team` whose security check `task` runs and waits for its verdict, with its pull request and check.
    fn running_check(&self, team: &TeamId, task: &TaskId) -> Option<(ItemId, PullRequest, SecurityCheckState)> {
        self.parts.state.team(team)?.items().iter().find_map(|item| {
            let check = item.security.as_ref()?;
            if check.task.as_ref() != Some(task) || check.state != SecurityState::Running {
                return None;
            }
            let ItemPhase::Approved { pr, .. } = item.phase() else {
                return None;
            };
            Some((item.id(), pr.clone(), check.clone()))
        })
    }

    /// Records `state` as the outcome of the security check of item `id`, logs `verdict` and saves the team's state.
    async fn settle(
        &mut self,
        located: &Located,
        id: ItemId,
        check: &SecurityCheckState,
        state: SecurityState,
        verdict: &str,
        findings: usize,
    ) -> Result<(), OwnerError> {
        self.set_check(&located.team, id, check, state)?;
        self.log_ended(located, id, check, verdict, findings)?;
        let look = Look {
            changed: true,
            ..Look::default()
        };
        self.finish_look(&located.team, look).await
    }

    /// Stores `state` in the security check of item `id`, keeping its tip, task and agent.
    fn set_check(
        &mut self,
        team: &TeamId,
        id: ItemId,
        check: &SecurityCheckState,
        state: SecurityState,
    ) -> Result<(), OwnerError> {
        let mut team_mut = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let mut item = team_mut.item_mut(id).ok_or_else(|| OwnerError::LostItem {
            team: team.clone(),
            item: id,
        })?;
        item.set_security_check(SecurityCheckState { state, ..check.clone() });
        Ok(())
    }

    /// Writes the question of a checker whose report asks the human, or cannot be read, and waits for the answer.
    pub(super) async fn ask_security_question(
        &mut self,
        pulls: &Pulls,
        located: &Located,
        asked: Asking<'_>,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let Asking {
            id,
            pr,
            check,
            answer,
            reason,
        } = asked;
        let Some(task) = check.task.clone() else {
            return Ok(());
        };
        let number = next_number(&self.member_mut(&task)?.1)
            .ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let agent = check.agent.as_ref().map_or_else(String::new, ToString::to_string);
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("pr", pr.number.to_string())?
            .with("head", check.tip.to_string())?
            .with("agent", agent)?
            .with("verdict", answer)?
            .with("findings", reason)?;
        let text = pulls.texts().render(AutopilotPrompt::SecurityQuestion, &values)?;
        self.write_question_rendered(&task, &text, number, now).await?;
        self.set_check(
            &located.team,
            id,
            check,
            SecurityState::AskingHuman { question: number },
        )?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(&task, located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(notice) => (TaskStatus::Questions, notice),
            Asked::Unusable { notice, .. } => (TaskStatus::Failed, Some(notice)),
        };
        // A checker that runs or waits takes the question's status, and one whose run never started takes it through
        // Running. Any other status is left as it is, and the question still waits in the file.
        match self.member_mut(&task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting => self.move_to(&task, &located.team, status, &mut events)?,
            // A checker whose run never started (its document cannot be read) takes the question's status through the
            // legal transitions, without a run: Queued -> Running -> status. Its question then waits for the human.
            TaskStatus::Queued => {
                self.move_to(&task, &located.team, TaskStatus::Running, &mut events)?;
                self.move_to(&task, &located.team, status, &mut events)?;
            }
            TaskStatus::Stopped
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {}
        }
        self.commit(&task, located, now, events, notice).await
    }

    /// Sends the item `id` back to fix the `findings` its security checker of `check` reported: they are recorded as the
    /// item's review findings, and the item goes to its team to fix them. Nothing starts at the fix-pass limit, or when no
    /// member can fix; the caller tells the human then. The item must be approved.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be changed.
    pub(super) fn send_back_for_security(
        &mut self,
        located: &Located,
        id: ItemId,
        check: &SecurityCheckState,
        pr: &PullRequest,
        findings: &[SecurityFinding],
        now: Timestamp,
    ) -> Result<SendBack, OwnerError> {
        let (Some(task), Some(agent)) = (check.task.clone(), check.agent.clone()) else {
            return Ok(SendBack::NoMember);
        };
        let team = self
            .parts
            .state
            .team(&located.team)
            .ok_or_else(|| OwnerError::LostTeam {
                team: located.team.clone(),
            })?;
        let progress = team.item(id).ok_or_else(|| OwnerError::LostItem {
            team: located.team.clone(),
            item: id,
        })?;
        let policy = RoundPolicy::new(team.merge(), self.parts.settings.config_for(team.repo()).review());
        let extra = progress
            .findings()
            .and_then(|ledger| ledger.verification())
            .map_or(0, |context| context.extra_fix_passes);
        let limit = policy.fix_passes.saturating_add(extra);
        if count(progress.review_requested_fix_passes()) >= limit {
            return Ok(SendBack::Limit);
        }
        let passes = count(progress.review_requested_fix_passes());
        let Some((assignee, branch)) = self.fix_assignment(&located.team, id, pr)? else {
            return Ok(SendBack::NoMember);
        };
        let reviewer: InvestigatorName = agent.as_str().parse()?;
        let review = Review {
            reviewer,
            task: task.clone(),
            requested_at: now,
            outcome: ReviewOutcome::Submitted {
                verdict: ReviewVerdict::RequestChanges,
                at: now,
            },
        };
        let report = Report {
            findings: findings.iter().map(security_finding).collect(),
            answers: Vec::new(),
        };
        let pass = NonZeroU32::MIN.saturating_add(passes);
        {
            let mut team = self
                .parts
                .state
                .team_mut(&located.team)
                .ok_or_else(|| OwnerError::LostTeam {
                    team: located.team.clone(),
                })?;
            let mut item = team.item_mut(id).ok_or_else(|| OwnerError::LostItem {
                team: located.team.clone(),
                item: id,
            })?;
            item.send_back_for_security(review.clone(), assignee, branch)
                .map_err(|source| OwnerError::Item {
                    team: located.team.clone(),
                    item: id,
                    source,
                })?;
            if item.findings().is_none() {
                item.start_findings();
            }
            if let Some(ledger) = item.findings_mut() {
                ledger.record(task.clone(), report);
                ledger.finish(std::slice::from_ref(&review), pass)?;
            }
        }
        tracing::info!(event = LogEvent::ItemPhaseChanged.as_str(), team = %located.team, item = %id,
            phase = "fixing", pr = %pr.number, task = %task,
            "a security check's block sends the item back to fix its findings");
        Ok(SendBack::Started)
    }

    /// The look of a fix pass that has just started on item `id`: it carries the item's status change to the event
    /// stream, as the human's answer that starts a fix pass does, so subscribers see the item go back to work.
    ///
    /// # Errors
    /// [`OwnerError`] when the item's round cannot be found.
    pub(super) fn fixing_look(&self, located: &Located, id: ItemId) -> Result<Look, OwnerError> {
        let round = self.round_of_item(&located.team, id)?;
        let mut look = Look {
            changed: true,
            ..Look::default()
        };
        look.events.push(EventKind::ItemStatus {
            team: located.team.clone(),
            item: id,
            round,
            status: ItemStatus::InProgress,
        });
        Ok(look)
    }

    /// Sends item `id` back to fix the findings of its refused security check: the findings are those the checker's saved
    /// report gives, or one finding saying that the report gives none. The human is told when nothing starts.
    ///
    /// # Errors
    /// [`OwnerError`] when the report cannot be read or the state cannot be changed.
    pub(in crate::daemon::owner) async fn send_back_refused_check(
        &mut self,
        located: &Located,
        id: ItemId,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let Some(check) = self
            .parts
            .state
            .team(&located.team)
            .and_then(|team| team.item(id))
            .and_then(|item| item.security.clone())
            .filter(|check| check.state == SecurityState::Refused)
        else {
            return Ok(());
        };
        let Some(task) = check.task.clone() else {
            return Ok(());
        };
        let Some(pr) = self
            .parts
            .state
            .team(&located.team)
            .and_then(|team| team.item(id))
            .and_then(|item| match item.phase() {
                ItemPhase::Approved { pr, .. } => Some(pr.clone()),
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Done { .. } => None,
            })
        else {
            return Ok(());
        };
        let pass = self
            .parts
            .state
            .team(&located.team)
            .and_then(|team| team.item(id))
            .map(report_pass)
            .ok_or_else(|| OwnerError::LostItem {
                team: located.team.clone(),
                item: id,
            })?;
        let text = self.parts.store.load_review_report(&task, pr.number, pass).await?;
        let findings = refused_findings(text.as_deref());
        let mut outcome = self.send_back_for_security(located, id, &check, &pr, &findings, now)?;
        if outcome == SendBack::Limit {
            // The human refused the checker's question at the fix-pass limit: that answer renews the allowance by the
            // configured fix passes, as an answer to a reviewer's question at the limit does.
            let policy = self
                .parts
                .state
                .team(&located.team)
                .map(|team| RoundPolicy::new(team.merge(), self.parts.settings.config_for(team.repo()).review()))
                .ok_or_else(|| OwnerError::LostTeam {
                    team: located.team.clone(),
                })?;
            if policy.fix_passes > 0 {
                {
                    let mut team_mut =
                        self.parts
                            .state
                            .team_mut(&located.team)
                            .ok_or_else(|| OwnerError::LostTeam {
                                team: located.team.clone(),
                            })?;
                    let mut item = team_mut.item_mut(id).ok_or_else(|| OwnerError::LostItem {
                        team: located.team.clone(),
                        item: id,
                    })?;
                    if item.findings().is_none() {
                        item.start_findings();
                    }
                    if let Some(context) = item.findings_mut().and_then(|ledger| ledger.verification_mut()) {
                        context.extra_fix_passes = context.extra_fix_passes.saturating_add(policy.fix_passes);
                    }
                }
                outcome = self.send_back_for_security(located, id, &check, &pr, &findings, now)?;
            }
        }
        if outcome == SendBack::Started {
            let look = self.fixing_look(located, id)?;
            return self.finish_look(&located.team, look).await;
        }
        if let Some(pulls) = self.pulls.clone() {
            let reason = match outcome {
                SendBack::Limit => "the change is refused, and the fix-pass limit is reached",
                SendBack::NoMember => "the change is refused, and no member of the team can fix it",
                SendBack::Started => "the change is refused",
            };
            self.notify_security(&pulls, located, &pr, &task, reason, now)?;
        }
        Ok(())
    }

    /// Tells the human about a block of the security check of `pr`, through the notice of the team's lead.
    fn notify_security(
        &mut self,
        pulls: &Pulls,
        located: &Located,
        pr: &PullRequest,
        task: &TaskId,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(&located.team)?;
        let values = Variables::new()
            .with("team", located.team.as_str())
            .and_then(|values| values.with("pr", pr.number.to_string()))
            .and_then(|values| values.with("task", task.as_str()))
            .and_then(|values| values.with("reason", reason));
        self.tell_human(pulls, AutopilotNotice::Security, values, &lead, now);
        Ok(())
    }

    /// The question a checker asks the human is answered `a` (merge) or anything else (refuse); the item's check
    /// records the answer, and the checker's task stops.
    pub(in crate::daemon::owner) fn security_question_item(
        &self,
        team: &TeamId,
        task: &TaskId,
        number: NonZeroU32,
    ) -> Option<ItemId> {
        self.parts
            .state
            .team(team)?
            .items()
            .iter()
            .find(|item| {
                item.security.as_ref().is_some_and(|check| {
                    check.task.as_ref() == Some(task)
                        && check.state == (SecurityState::AskingHuman { question: number })
                })
            })
            .map(agent_core::state::ItemProgress::id)
    }

    /// Records the human's answer to the security question of item `id`: `a` or `allow` allows the change, any other
    /// answer refuses it.
    pub(in crate::daemon::owner) fn answer_security_question(
        &mut self,
        team: &TeamId,
        id: ItemId,
        file: &QuestionsFile,
    ) -> Result<(TaskStatus, Option<IdleCause>), OwnerError> {
        let verdict = file.entries().first().and_then(agent_core::questions::Entry::verdict);
        let state = if answer_allows(verdict) {
            SecurityState::Allowed
        } else {
            SecurityState::Refused
        };
        let check = self
            .parts
            .state
            .team(team)
            .and_then(|team| team.item(id))
            .and_then(|item| item.security.clone())
            .ok_or_else(|| OwnerError::LostItem {
                team: team.clone(),
                item: id,
            })?;
        self.set_check(team, id, &check, state)?;
        Ok((TaskStatus::Stopped, Some(IdleCause::Stopped(StopCause::Human))))
    }
}

/// A security check that asks the human: the item, its pull request and check, the answer shown in the question and
/// the reason the question gives.
pub(super) struct Asking<'a> {
    /// The item whose check asks.
    pub(super) id: ItemId,
    /// The pull request of the item.
    pub(super) pr: &'a PullRequest,
    /// The check as the item keeps it while the checker runs.
    pub(super) check: &'a SecurityCheckState,
    /// The checker's answer shown in the question text: `BLOCK` or `ASK HUMAN`.
    pub(super) answer: &'static str,
    /// What the question tells the human.
    pub(super) reason: &'a str,
}

impl Owner {
    /// Logs the outcome `verdict` with its `findings` of the security check of item `id`: the event has one fixed level,
    /// so the verdict word tells the outcome apart.
    pub(super) fn log_ended(
        &self,
        located: &Located,
        id: ItemId,
        check: &SecurityCheckState,
        verdict: &str,
        findings: usize,
    ) -> Result<(), OwnerError> {
        let lost = || OwnerError::LostItem {
            team: located.team.clone(),
            item: id,
        };
        let team = self.parts.state.team(&located.team).ok_or_else(lost)?;
        let item = team.item(id).ok_or_else(lost)?;
        let ItemPhase::Approved { pr, .. } = item.phase() else {
            return Err(lost());
        };
        let round = team.round_of(id).ok_or_else(lost)?.id().clone();
        let task = check.task.as_ref().map_or_else(String::new, ToString::to_string);
        let agent = check.agent.as_ref().map_or_else(String::new, ToString::to_string);
        tracing::info!(event = LogEvent::SecurityCheckEnded.as_str(), team = %located.team, round = %round,
            task = %task, agent = %agent, pr = %pr.number, tip = %check.tip, verdict, findings,
            "the security checker's answer is read and acted on");
        Ok(())
    }
}

/// The review finding a security finding stands for: a blocking finding under `security` and the threat's rule, at its
/// place, so that wherever the findings are listed it is told apart from a reviewer's. A finding without a threat is
/// filed under the security check as a whole.
fn security_finding(finding: &SecurityFinding) -> Finding {
    let rule = if finding.threat.is_empty() {
        "security".to_owned()
    } else {
        format!("security {}", finding.threat)
    };
    Finding {
        severity: Severity::Blocker,
        rule,
        place: finding.place.clone(),
        text: finding.text.clone(),
        check: format!("the problem at {} is gone", finding.place),
    }
}

/// The findings a refused check hands to its fix pass. A report with findings gives them; a text the parser cannot
/// read is the diagnostic the harness saved for the question (the document that cannot be read), and it is the
/// finding itself; otherwise the report gives nothing and the finding says so.
fn refused_findings(text: Option<&str>) -> Vec<SecurityFinding> {
    let generic = || SecurityFinding {
        id: String::new(),
        threat: String::new(),
        place: "the security check".to_owned(),
        text: "the human refused the security checker's question; its report gives no finding".to_owned(),
    };
    match text.map(security_verdict::parse) {
        Some(Ok(report)) if !report.findings.is_empty() => report.findings,
        // The parser's problem is not needed: the text itself is the diagnostic, and an empty text falls back below.
        Some(Err(_)) if text.is_some_and(|raw| !raw.trim().is_empty()) => vec![SecurityFinding {
            id: String::new(),
            threat: String::new(),
            place: "the security check".to_owned(),
            text: text.unwrap_or_default().trim().to_owned(),
        }],
        Some(Ok(_) | Err(_)) | None => vec![generic()],
    }
}

/// `report` without its closing `STATUS:` line, which is for the harness and not for the readers of the pull request.
fn without_status_line(report: &str) -> String {
    let trimmed = report.trim_end();
    match trimmed.rsplit_once('\n') {
        Some((before, last)) if last.trim_start().starts_with("STATUS:") => before.to_owned(),
        None if trimmed.trim_start().starts_with("STATUS:") => String::new(),
        _ => trimmed.to_owned(),
    }
}
