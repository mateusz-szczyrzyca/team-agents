//! The verdicts: what a reviewer's final message leads to — its report is kept and posted, its verdict recorded, and the
//! round machine says what follows.

use super::waiting::WaitingStep;
use agent_core::config::ModelName;
use agent_core::decide::round::{RoundError, RoundPolicy};
use agent_core::history::HistoryEvent;
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::review_findings::Report;
use agent_core::state::{ItemPhase, PullRequest, ReviewOutcome, RoundEnd, Team, Timestamp};
use agent_core::status::ReviewVerdict;
use agent_runtime::git::Revision;
use agent_runtime::github::CommentReview;
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;

use super::super::teams::Look;
use crate::daemon::merge::{Next, VerdictError, after_verdict, count};
use crate::daemon::review::{ReportRefusal, VerdictProblem, parse_verdict, report_text, report_without_verdict};
use crate::daemon::team::Why;

use super::super::{Located, Owner, OwnerError};
use super::{Announcement, AutopilotNotice, Lead, PublishError, Pulls};

/// How many times a report without a verdict is sent back before the human is told.
pub(super) const MAX_VERDICT_BOUNCES: u32 = 2;

/// Why a review does not come, for the human, when its reviewer reports without a verdict.
const NO_VERDICT_LINE: &str =
    "it ended its review again and again without a `VERDICT:` line, so its review does not count.";

/// A review that was asked of a reviewer, as the state keeps it, and where it was found.
pub(super) struct Offered {
    /// When the review was asked.
    pub(super) requested_at: Timestamp,
    /// The item it was found in.
    pub(super) item: ItemId,
    /// The pull request.
    pub(super) pr: PullRequest,
    /// The investigator that reviews.
    pub(super) reviewer: agent_core::ids::InvestigatorName,
    /// The fix passes the pull request had had when the review was asked.
    pub(super) pass: usize,
}

/// What a verdict knows of the commit its verifier reviewed.
enum Reviewed {
    /// The pull request is not verified by rotation: no commit is kept.
    NotRotating,
    /// The commit the verifier reviewed.
    Head(agent_core::state::CommitId),
    /// Git cannot read it now: the verdict waits.
    Held,
}

/// The review a reviewer's final message answers: the pull request, its items and when it was asked.
pub(super) struct Asked {
    /// The pull request.
    pub(super) pr: PullRequest,
    /// The items of the pull request that have the review pending, in the order of the list.
    pub(super) items: Vec<ItemId>,
    /// The fix passes the pull request has had.
    pub(super) passes: usize,
    /// The investigator that reviews.
    pub(super) reviewer: agent_core::ids::InvestigatorName,
}

impl Owner {
    /// Takes the final message of the reviewer `task`, whose run ended with `STATUS: DONE`: its verdict is recorded, posted
    /// on the pull request and acted on.
    ///
    /// # Errors
    /// [`OwnerError`] when the state or a file of the home cannot be written.
    pub(in crate::daemon::owner) async fn review_ended(
        &mut self,
        task: &TaskId,
        located: &Located,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        if self.opinion_ended(&pulls, task, located, message).await? {
            return Ok(());
        }
        let Some(message) = message else {
            return Ok(());
        };
        let started = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.runs().last().map(agent_core::state::Run::started_at));
        let Some(started) = started else {
            return Ok(());
        };
        // A review pass waits for every review that was asked, so a report answers a review that is pending or none: one
        // of a reviewer that was replaced, or that was woken with nothing to review.
        let Some(asked) = self.answered_by(&located.team, task, started) else {
            tracing::info!(
                event = LogEvent::ReviewReportLate.as_str(),
                team = %located.team,
                task = %task,
                "a reviewer ended with nothing that it was asked to review: its report is not taken"
            );
            return Ok(());
        };
        match parse_verdict(message) {
            Ok(verdict) => self.take_verdict(&pulls, task, located, &asked, verdict, message).await,
            Err(problem) => self.send_back(&pulls, task, located, &asked, &problem).await,
        }
    }

    /// The review that a run of the reviewer `task` that started at `started` answers: the latest review asked of it at or
    /// before that time that is still pending.
    pub(super) fn answered_by(&self, team: &TeamId, task: &TaskId, started: Timestamp) -> Option<Asked> {
        let team = self.parts.state.team(team)?;
        answer_among(offered_reviews(team, task), started)
    }

    /// A report without a verdict: the reviewer is asked for it again, and after [`MAX_VERDICT_BOUNCES`] times the human is
    /// told.
    pub(super) async fn send_back(
        &mut self,
        pulls: &Pulls,
        task: &TaskId,
        located: &Located,
        asked: &Asked,
        problem: &VerdictProblem,
    ) -> Result<(), OwnerError> {
        let count = self.watch.bounces.entry(task.clone()).or_insert(0);
        *count = count.saturating_add(1);
        let count = *count;
        tracing::warn!(
            event = LogEvent::RunEndedWithoutStatus.as_str(),
            task = %task,
            pr = %asked.pr.number,
            ?problem,
            count,
            "a reviewer's report was refused"
        );
        if count <= MAX_VERDICT_BOUNCES {
            let mut look = Look::default();
            let why = match problem {
                VerdictProblem::Findings(problem) => Why::ReviewFormat(problem.clone()),
                VerdictProblem::Missing | VerdictProblem::Unreadable { .. } => Why::VerdictMissing,
            };
            self.release(task, why, &mut look)?;
            return self.finish_look(&located.team, look).await;
        }
        let announcement = Announcement::NoVerdict { task: task.clone() };
        if !self.watch.announced.insert(announcement) {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let lead = self.lead_of(&located.team)?;
        if let VerdictProblem::Findings(problem) = problem {
            let forms = match self
                .parts
                .state
                .team(&located.team)
                .and_then(|team| team.item(problem.item))
                .and_then(|item| item.findings())
            {
                Some(ledger) => super::responses::verifier_forms(&pulls.texts, ledger)?,
                None => String::new(),
            };
            let reason = super::responses::answer_diagnostic(&pulls.texts, &problem.problem.detail, &forms)?;
            let values = Variables::new()
                .with("team", located.team.as_str())
                .and_then(|v| {
                    v.with(
                        "items",
                        asked
                            .items
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                })
                .and_then(|v| v.with("reason", reason))
                .and_then(|v| v.with("bounces", count.to_string()))
                .and_then(|v| v.with("task", task.as_str()))
                .and_then(|v| v.with("reviewer", asked.reviewer.as_str()))
                .and_then(|v| v.with("pr", asked.pr.number.to_string()));
            self.tell_human(pulls, AutopilotNotice::ReportRefused, values, &lead, now);
        } else {
            let values = Variables::new()
                .with("reviewer", asked.reviewer.as_str())
                .and_then(|values| values.with("pr", asked.pr.number.to_string()))
                .and_then(|values| values.with("task", task.as_str()))
                .and_then(|values| values.with("why", NO_VERDICT_LINE));
            self.tell_human(pulls, AutopilotNotice::NoVerdict, values, &lead, now);
        }
        Ok(())
    }

    /// Retains verifier votes and severity changes in round history.
    fn record_finding_decisions(
        &mut self,
        team_id: &TeamId,
        asked: &Asked,
        decisions: Vec<(std::num::NonZeroU32, agent_core::review_findings::Answer)>,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let passes = count(asked.passes);
        let by: AgentName = asked.reviewer.as_str().parse()?;
        for (number, answer) in decisions {
            use agent_core::review_findings::Answer;
            let event = match answer {
                Answer::Accepted { why } => HistoryEvent::FindingAccepted {
                    pr: asked.pr.number,
                    number,
                    pass: passes,
                    by: by.clone(),
                    why,
                },
                Answer::Rejected { why } => HistoryEvent::FindingRejected {
                    pr: asked.pr.number,
                    number,
                    pass: passes,
                    by: by.clone(),
                    why,
                },
                Answer::Raised { severity, why } => HistoryEvent::FindingRaised {
                    pr: asked.pr.number,
                    number,
                    pass: passes,
                    by: by.clone(),
                    why: format!("[{}] {why}", severity.word()),
                },
                Answer::Resolved | Answer::Open { .. } => continue,
            };
            self.record_event_at(now, team_id, self.rounds_of_items(team_id, &asked.items), event);
        }
        Ok(())
    }

    /// The commit the verifier `task` reviewed for `asked`, read before anything of its verdict is recorded.
    ///
    /// Only a pull request that is verified by rotation keeps the reviewed head, so the protocols that started earlier
    /// never run the Git lookup. When git cannot read it the step waits, and the verdict is held and taken again at a
    /// later look, after the step's pause or the human's resume.
    ///
    /// # Errors
    /// [`OwnerError`] when the lead or the reviewer's name cannot be found, or the clock fails.
    async fn reviewed_head(&mut self, team_id: &TeamId, task: &TaskId, asked: &Asked) -> Result<Reviewed, OwnerError> {
        let rotating = asked.items.iter().any(|id| {
            self.parts
                .state
                .team(team_id)
                .and_then(|team| team.item(*id))
                .and_then(|item| item.findings())
                .is_some_and(|ledger| ledger.verification().is_some())
        });
        if !rotating {
            return Ok(Reviewed::NotRotating);
        }
        let agent: AgentName = asked.reviewer.as_str().parse()?;
        let repo = self.lead_of(team_id)?.repo;
        let place = self.place_of(team_id, &asked.items);
        let git = self.worktree_git(&repo, task, &agent);
        Ok(self
            .head_of(
                &place,
                team_id,
                WaitingStep::ReadReviewedHead,
                Some(asked.pr.number),
                git,
            )
            .await?
            .map_or(Reviewed::Held, Reviewed::Head))
    }

    /// Records the verdict `verdict` of the reviewer `task`, keeps and posts its report, and does what the round does next.
    pub(super) async fn take_verdict(
        &mut self,
        pulls: &Pulls,
        task: &TaskId,
        located: &Located,
        asked: &Asked,
        verdict: ReviewVerdict,
        message: &str,
    ) -> Result<(), OwnerError> {
        let team_id = &located.team;
        // Parse every target before any verdict, report file or ledger is changed. Recording consumes these exact
        // reports, so there is no second interpretation that could refuse a partially recorded review.
        let reports = match self.review_reports(team_id, asked, verdict, message) {
            Ok(reports) => reports,
            Err(problem) => {
                return self
                    .send_back(pulls, task, located, asked, &VerdictProblem::Findings(problem))
                    .await;
            }
        };
        let reviewed = match self.reviewed_head(team_id, task, asked).await? {
            Reviewed::NotRotating => None,
            Reviewed::Head(head) => Some(head),
            Reviewed::Held => {
                self.watch.held_verdicts.insert(task.clone(), message.to_owned());
                return Ok(());
            }
        };
        self.watch.bounces.remove(task);
        let now = Timestamp::now(&self.parts.clock)?;
        let report = report_text(message);
        let passes = count(asked.passes);
        self.parts
            .store
            .save_review_report(task, asked.pr.number, passes, &report)
            .await?;
        let independent = self
            .parts
            .state
            .team(team_id)
            .is_some_and(|team| crate::daemon::review::independent_first_review(team, task));
        let lead = self.lead_of(team_id)?;
        let next = self.decide(team_id, asked, verdict);
        let mut look = Look::default();
        self.record_verdict(team_id, task, asked, verdict, now, &mut look)?;
        let decisions = self.finding_decisions(team_id, &reports);
        self.record_finding_decisions(team_id, asked, decisions, now)?;
        let completed = self.record_findings(team_id, task, asked, reports)?;
        if completed && let Some(head) = reviewed {
            let mut team = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            for id in &asked.items {
                let mut item = team.item_mut(*id).ok_or_else(|| OwnerError::LostItem {
                    team: team_id.clone(),
                    item: *id,
                })?;
                if let Some(ledger) = item.findings_mut() {
                    ledger.accepted_at(&head);
                    if let Some(context) = ledger.verification_mut() {
                        context.reviewed_head = Some(head.clone());
                    }
                }
            }
        }
        self.record_event_at(
            now,
            team_id,
            self.rounds_of_items(team_id, &asked.items),
            HistoryEvent::ReviewSubmitted {
                pr: asked.pr.number,
                pass: passes,
                reviewer: asked.reviewer.clone(),
                task: task.clone(),
                verdict,
                report: report.clone(),
            },
        );
        if independent {
            if completed {
                self.post_pass_reviews(pulls, &lead, team_id, asked).await;
            }
        } else {
            self.post_review(pulls, &lead, task, asked, verdict, &report).await;
        }
        if completed {
            self.post_findings(pulls, &lead, team_id, asked).await;
        }
        if let Some(next) = next {
            self.apply_next(team_id, &lead, asked, next, &mut look)?;
        }
        look.changed = true;
        self.finish_look(team_id, look).await
    }

    /// Publishes the completed independent pass in request order, using the saved reports across restarts.
    async fn post_pass_reviews(&mut self, pulls: &Pulls, lead: &Lead, team: &TeamId, asked: &Asked) {
        let reviews = asked
            .items
            .first()
            .and_then(|id| self.parts.state.team(team)?.item(*id))
            .and_then(|item| match item.phase() {
                ItemPhase::InReview { reviews, .. } => Some(reviews.clone()),
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => None,
            })
            .unwrap_or_default();
        for review in reviews {
            let ReviewOutcome::Submitted { verdict, .. } = review.outcome else {
                continue;
            };
            let report = match self
                .parts
                .store
                .load_review_report(&review.task, asked.pr.number, count(asked.passes))
                .await
            {
                Ok(Some(report)) => report,
                Ok(None) => {
                    // Publication is best effort: the recorded verdict still decides the round.
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), task = %review.task,
                        pr = %asked.pr.number, "saved review report is missing; cannot publish it");
                    continue;
                }
                Err(error) => {
                    // Publication is best effort, as with an unavailable GitHub.
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), task = %review.task,
                        pr = %asked.pr.number, error = %error_chain(&error), "cannot load held review for publication");
                    continue;
                }
            };
            let source = Asked {
                pr: asked.pr.clone(),
                items: asked.items.clone(),
                passes: asked.passes,
                reviewer: review.reviewer,
            };
            self.post_review(pulls, lead, &review.task, &source, verdict, &report)
                .await;
        }
    }

    /// Selects the pull request's verifier decisions once for its shared round history.
    fn finding_decisions(
        &self,
        team_id: &TeamId,
        reports: &[(ItemId, Report)],
    ) -> Vec<(std::num::NonZeroU32, agent_core::review_findings::Answer)> {
        reports
            .first()
            .filter(|(id, _)| {
                self.parts
                    .state
                    .team(team_id)
                    .and_then(|team| team.item(*id))
                    .and_then(|item| item.findings())
                    .is_some_and(|ledger| ledger.disputes().is_some())
            })
            .map_or_else(Vec::new, |(_, report)| report.answers.clone())
    }

    /// Checks each ledger that will receive the report, without mutating any of them.
    fn review_reports(
        &self,
        team_id: &TeamId,
        asked: &Asked,
        verdict: ReviewVerdict,
        message: &str,
    ) -> Result<Vec<(ItemId, Report)>, ReportRefusal> {
        let mut reports = Vec::new();
        for id in &asked.items {
            let Some(item) = self.parts.state.team(team_id).and_then(|team| team.item(*id)) else {
                continue;
            };
            if !matches!(item.phase(), ItemPhase::InReview { .. }) {
                continue;
            }
            if let Some(ledger) = item.findings() {
                let report = ledger
                    .parse_report(message, verdict)
                    .map_err(|problem| ReportRefusal { item: *id, problem })?;
                reports.push((*id, report));
            }
        }
        Ok(reports)
    }

    /// Stages a parsed report and finalizes numbers only after every requested report is in.
    fn record_findings(
        &mut self,
        team_id: &TeamId,
        task: &TaskId,
        asked: &Asked,
        reports: Vec<(ItemId, Report)>,
    ) -> Result<bool, OwnerError> {
        let mut completed = false;
        for (id, report) in reports {
            let mut team = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let mut item = team.item_mut(id).ok_or_else(|| OwnerError::LostItem {
                team: team_id.clone(),
                item: id,
            })?;
            let reviews = match item.phase() {
                ItemPhase::InReview { reviews, .. } => reviews.clone(),
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => continue,
            };
            let Some(ledger) = item.findings_mut() else {
                continue;
            };
            ledger.record(task.clone(), report);
            if reviews
                .iter()
                .all(|review| matches!(review.outcome, ReviewOutcome::Submitted { .. }))
            {
                let pass = std::num::NonZeroU32::new(count(asked.passes).saturating_add(1))
                    .ok_or(agent_core::state::FindingNumbersExhausted::Exhausted)?;
                ledger.finish(&reviews, pass)?;
                completed = true;
            }
        }
        Ok(completed)
    }

    /// What the verdict leads to, by the round machine; `None` when the round does not take it, which is told: the
    /// verdict is recorded all the same.
    pub(super) fn decide(&self, team_id: &TeamId, asked: &Asked, verdict: ReviewVerdict) -> Option<Next> {
        let team = self.parts.state.team(team_id)?;
        let progress = asked.items.first().and_then(|id| team.item(*id))?;
        let policy = RoundPolicy::new(team.merge(), self.config_for_team(team_id).review());
        match after_verdict(progress, &asked.reviewer, verdict, policy) {
            Ok(next) => {
                log_decision(
                    "after_verdict",
                    &format!(
                        "pr={}, reviewer={}, verdict={verdict:?}",
                        asked.pr.number, asked.reviewer
                    ),
                    &format!("{next:?}"),
                );
                Some(next)
            }
            Err(VerdictError::Round(RoundError::NotExpected { .. })) => {
                tracing::info!(
                    event = LogEvent::ReviewReportLate.as_str(),
                    team = %team_id,
                    pr = %asked.pr.number,
                    "a verdict came after the review pass was decided: it is recorded and changes nothing"
                );
                None
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::RunEndedWithoutStatus.as_str(),
                    team = %team_id,
                    pr = %asked.pr.number,
                    error = %error_chain(&error),
                    "the round does not take a verdict: it is recorded and changes nothing"
                );
                None
            }
        }
    }

    /// Records the outcome of the review of `task` in every item of the pull request.
    pub(super) fn record_verdict(
        &mut self,
        team_id: &TeamId,
        task: &TaskId,
        asked: &Asked,
        verdict: ReviewVerdict,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        for id in &asked.items {
            let mut team_mut = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let mut item = team_mut.item_mut(*id).ok_or_else(|| OwnerError::LostItem {
                team: team_id.clone(),
                item: *id,
            })?;
            item.submit_review(task, verdict, now)
                .map_err(|source| OwnerError::Review {
                    team: team_id.clone(),
                    item: *id,
                    source,
                })?;
            team_mut.record_activities(now);
            let round = self.round_of_item(team_id, *id)?;
            look.events.push(EventKind::ReviewSubmitted {
                team: team_id.clone(),
                item: *id,
                round,
                reviewer: asked.reviewer.clone(),
                verdict,
            });
        }
        Ok(())
    }

    /// Posts the report of the reviewer `task` on the pull request as a comment review that names the commit it reviewed.
    /// The harness opens the pull request and posts the reviews with one account, which GitHub does not let approve its
    /// own pull request: the verdict is in the report.
    ///
    /// A review that cannot be posted is logged and does not hold the round: the verdict counts, and the report is in the
    /// task's directory.
    pub(super) async fn post_review(
        &mut self,
        pulls: &Pulls,
        lead: &Lead,
        task: &TaskId,
        asked: &Asked,
        verdict: ReviewVerdict,
        report: &str,
    ) {
        if let Err(error) = self.try_post_review(pulls, lead, task, asked, verdict, report).await {
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                task = %task,
                pr = %asked.pr.number,
                error = %error_chain(&error),
                "a review cannot be posted on the pull request: its verdict counts and its report is kept"
            );
        }
    }

    /// See [`Owner::post_review`].
    pub(super) async fn try_post_review(
        &mut self,
        pulls: &Pulls,
        lead: &Lead,
        task: &TaskId,
        asked: &Asked,
        verdict: ReviewVerdict,
        report: &str,
    ) -> Result<(), PublishError> {
        let agent: AgentName = asked.reviewer.as_str().parse()?;
        let git = self.worktree_git(&lead.repo, task, &agent)?;
        let head = git.rev_parse(&Revision::Head).await?;
        let github = self.github_for(pulls, &lead.repo, &git).await?;
        let client = match self.parts.settings.config.investigator(&asked.reviewer) {
            Some(inv) => crate::daemon::notice::client_label(Some(inv.cli), inv.model.as_ref().map(ModelName::as_str)),
            None => String::new(),
        };
        let verdict_line = match verdict {
            ReviewVerdict::Approve => pulls.texts.render(
                AutopilotPrompt::ReviewVerdictApprove,
                // One mark on GitHub: the double one is the notification's "ready to merge", which one review is not.
                &Variables::new().with("icon", agent_core::notice_status::NoticeStatus::Done.icon())?,
            )?,
            ReviewVerdict::RequestChanges => pulls.texts.render(
                AutopilotPrompt::ReviewVerdictRequestChanges,
                &Variables::new().with("icon", agent_core::notice_status::NoticeStatus::Failed.icon())?,
            )?,
        };
        let pass = count(asked.passes).saturating_add(1).to_string();
        let stripped_report = report_without_verdict(report);
        let body = pulls.texts.render(
            AutopilotPrompt::ReviewComment,
            &Variables::new()
                .with("reviewer", asked.reviewer.as_str())?
                .with("client", &client)?
                .with("verdict", verdict_line.trim_end())?
                .with("pass", &pass)?
                .with("commit", head.as_str())?
                .with("report", &stripped_report)?,
        )?;
        let body = self.link_commits(&lead.repo, &git, &head, &body).await;
        github
            .post_comment_review(
                asked.pr.number,
                &CommentReview {
                    body: body.trim_end().to_owned(),
                    commit: head,
                },
            )
            .await?;
        Ok(())
    }

    /// Keeps a qualified integration lead, otherwise gives the fixes to a qualified member on its own branch.
    pub(super) fn fix_assignment(
        &self,
        team_id: &TeamId,
        id: ItemId,
        pr: &PullRequest,
    ) -> Result<Option<(AgentName, agent_core::ids::BranchName)>, OwnerError> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let Some(member) = agent_core::decide::assign::dispatch::fixer(team, id) else {
            return Ok(None);
        };
        let name: AgentName = member.agent().name().parse()?;
        if team.publication() == agent_core::config::PublicationMode::PerItem {
            log_decision(
                "after_verdict",
                &format!("item={id}, pr={}", pr.number),
                &format!(
                    "fixer={name}, branch={}; per-item: fixes stay with the holder",
                    pr.branch
                ),
            );
            return Ok(Some((name, pr.branch.clone())));
        }
        let roster = team.crew().roster();
        if roster.first().is_some_and(|(_, lead)| lead.task() == member.task()) {
            return Ok(Some((name, pr.branch.clone())));
        }
        let suffix = team
            .round_of(id)
            .and_then(agent_core::state::Round::part)
            .map_or_else(String::new, |key| key.to_string());
        let branch =
            agent_core::decide::assign::dispatch::work_branch_name(&name, member.task(), format!("{id}{suffix}"))
                .parse()
                .map_err(|source| OwnerError::Assign {
                    team: team_id.clone(),
                    source: crate::daemon::team::AssignmentError::Branch {
                        item: id,
                        task: member.task().clone(),
                        source,
                    },
                })?;
        Ok(Some((name, branch)))
    }

    /// Does what the verdict led to, in every item of the pull request.
    pub(super) fn apply_next(
        &mut self,
        team_id: &TeamId,
        _lead: &Lead,
        asked: &Asked,
        next: Next,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let mut approved = false;
        for id in &asked.items {
            let assignment = if matches!(next, Next::FixPass { .. }) {
                let Some(assignment) = self.fix_assignment(team_id, *id, &asked.pr)? else {
                    continue;
                };
                Some(assignment)
            } else {
                None
            };
            let mut team_mut = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let mut item = team_mut.item_mut(*id).ok_or_else(|| OwnerError::LostItem {
                team: team_id.clone(),
                item: *id,
            })?;
            let ItemPhase::InReview { pr, reviews } = item.phase().clone() else {
                continue;
            };
            let after = match next {
                Next::Wait | Next::AskHuman => continue,
                Next::Merge | Next::HandToHuman => ItemPhase::Approved { pr, reviews },
                Next::FixPass { .. } => {
                    let Some((assignee, branch)) = assignment else {
                        continue;
                    };
                    ItemPhase::Fixing { assignee, branch, pr }
                }
            };
            let status = after.kind().status();
            item.advance(after).map_err(|source| OwnerError::Item {
                team: team_id.clone(),
                item: *id,
                source,
            })?;
            // One approval for the pull request, though its items move one by one; before the round of a hand-over closes.
            if !approved && matches!(next, Next::Merge | Next::HandToHuman) {
                approved = true;
                let rounds = self.rounds_of_items(team_id, &asked.items);
                self.record_event(
                    team_id,
                    rounds.clone(),
                    HistoryEvent::PullApproved { pr: asked.pr.number },
                );
                if matches!(next, Next::HandToHuman) {
                    self.record_event(team_id, rounds, HistoryEvent::PullHandedOver { pr: asked.pr.number });
                }
            }
            let round = self.round_of_item(team_id, *id)?;
            {
                let span = tracing::error_span!("round", team = %team_id, rounds = %round);
                let _entered = span.enter();
                tracing::info!(
                    event = LogEvent::ItemPhaseChanged.as_str(),
                    team = %team_id,
                    item = %id,
                    phase = %status.as_str(),
                    pr = %asked.pr.number,
                    "an item changed phase after a review verdict"
                );
            }
            look.events.push(EventKind::ItemStatus {
                team: team_id.clone(),
                item: *id,
                round,
                status,
            });
            // The pull request of a team that does not merge by itself is the human's from its approval on: the round
            // ends there.
            if matches!(next, Next::HandToHuman) {
                let now = Timestamp::now(&self.parts.clock)?;
                self.close_item_round(team_id, *id, RoundEnd::Approved, now, look)?;
            }
        }
        Ok(())
    }
}

/// The reviews of the reviewer `task` that are pending in `team`.
fn offered_reviews(team: &Team, task: &TaskId) -> Vec<Offered> {
    let mut offered = Vec::new();
    for progress in team.items() {
        let ItemPhase::InReview { pr, reviews } = progress.phase() else {
            continue;
        };
        let pending = reviews
            .iter()
            .find(|review| review.task == *task && matches!(review.outcome, ReviewOutcome::Pending));
        if let Some(review) = pending {
            offered.push(Offered {
                requested_at: review.requested_at,
                item: progress.id(),
                pr: pr.clone(),
                reviewer: review.reviewer.clone(),
                pass: progress.completed_review_passes(),
            });
        }
    }
    offered
}

/// What a run that started at `started` answers among the `offered` reviews: those of one pull request asked at the
/// latest time that is not after it.
fn answer_among(offered: Vec<Offered>, started: Timestamp) -> Option<Asked> {
    let latest = offered
        .iter()
        .map(|found| found.requested_at)
        .filter(|requested| *requested <= started)
        .max()?;
    let answered: Vec<Offered> = offered
        .into_iter()
        .filter(|found| found.requested_at == latest)
        .collect();
    let first = answered.first()?;
    let of_pr: Vec<&Offered> = answered
        .iter()
        .filter(|found| found.pr.number == first.pr.number)
        .collect();
    Some(Asked {
        pr: first.pr.clone(),
        items: of_pr.iter().map(|found| found.item).collect(),
        // An item that joined a fix pass has none of its own: the pull request is at the most advanced item's pass.
        passes: of_pr.iter().map(|found| found.pass).max().unwrap_or(first.pass),
        reviewer: first.reviewer.clone(),
    })
}

#[cfg(test)]
mod tests;
