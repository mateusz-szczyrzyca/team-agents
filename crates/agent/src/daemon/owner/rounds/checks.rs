//! The checks before a review, carried out: reading what the round did from git, asking the round machine what it comes
//! to, and what follows — the team is sent back with the reasons, the human is asked, or the review goes on.
//!
//! The round of a publication is checked when its branch is ready — the lead waits and its gate passed at the tip — and
//! before the pull request goes to the reviewers: for a first round after the draft is opened and before it is marked
//! ready, for a fix pass before the branch is pushed. What the checks hold for each item — passes, what the human allowed,
//! the question they wait on, what the lead is still to be told — is the record in the lead's task directory
//! (`checks.json`), so that a daemon that restarts goes on. Without a `checks` table for the repository nothing is checked.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::str::FromStr;

use std::collections::{BTreeMap, BTreeSet};

use agent_core::config::{AbsolutePath, Census, RepoName};
use agent_core::decide::checks::commits::{self, CommitFinding, Said, Settled};
use agent_core::decide::checks::release::{
    ReleaseRound, ReleaseText, VersionRound, reserved_release_issues, version_or_release_issues,
};
use agent_core::decide::checks::{
    Change, DirVersions, FileChange, Issue, IssueKind, Judge, Lines, RoundFacts, Subject, TargetVersion, UnchangedLine,
    allowance_holds, allowance_kept, assess_pushed, markers,
};
use agent_core::decide::checks::{removed_test_issues, versions};
use agent_core::decide::control::DecidedBy;
use agent_core::decide::disclosure::{test_fix_section, with_section};
use agent_core::decide::release_commits::pending_release;
use agent_core::decide::round::{AskReason, Checking, ChecksPolicy, ChecksStep, CommitsLeft};
use agent_core::history::{CheckOutcome, HistoryEvent};
use agent_core::ids::{BranchName, ItemId, TaskId, TeamId};
use agent_core::prompt::Variables;
use agent_core::repo_path::{PathPatterns, RepoPath};
use agent_core::state::{
    Asked, Basis, ChecksQuestionIssue, ChecksQuestionKind, ChecksRecord, CommitId, Covers, PrNumber, Sent, Timestamp,
};
use agent_runtime::git::{Git, GitError, Revision};
use agent_runtime::history::log_decision;
use agent_runtime::notify::Notification;
use agent_runtime::text_file::replace_text_file;

use super::super::start::next_number;
use super::super::{Owner, OwnerError};
use super::publish::{Ready, Site};
use super::{Announcement, Lead, PublishError, Pulls};
use crate::daemon::checks::{
    CommitQuestion, MAX_RELAYS, authored, grouped_decisions, named, questions_with_commits, reason, team_message,
};
use crate::daemon::gate::GateQueue;
use crate::daemon::notice::{NoticeContext, NoticeKind, layout_notification};
use crate::daemon::questions;
use crate::daemon::team::Why;

use super::super::teams::Look;

/// The permission bits of a questions file the harness writes: the owner writes it, everybody may read it.
const QUESTIONS_FILE_MODE: u32 = 0o644;

/// Retains every issue kind for a question's subjects; an unclassified subject requires the human.
fn question_issues(issues: &[Issue], subjects: &[Subject]) -> Vec<ChecksQuestionIssue> {
    let mut known = BTreeSet::new();
    let mut evidence = Vec::new();
    for issue in issues {
        let subject = issue.subject();
        let kind = match issue.kind() {
            IssueKind::TestChanged(_) => ChecksQuestionKind::TestChanged,
            IssueKind::RemovedTest
            | IssueKind::ProtectedChanged
            | IssueKind::RedTestEdited
            | IssueKind::NoTests
            | IssueKind::CodeBeforeRed
            | IssueKind::Marker(_)
            | IssueKind::VersionNotRaised
            | IssueKind::VersionRaisedWithoutChange
            | IssueKind::ReleaseFragmentMissing
            | IssueKind::ReleaseFragmentInvalid
            | IssueKind::ReleaseFragmentTags
            | IssueKind::ReleaseFragmentWithoutCode
            | IssueKind::ReleaseFileTouched => ChecksQuestionKind::HumanOnly,
        };
        known.insert(subject.clone());
        evidence.push(ChecksQuestionIssue { subject, kind });
    }
    evidence.extend(
        subjects
            .iter()
            .filter(|subject| !known.contains(*subject))
            .map(|subject| ChecksQuestionIssue {
                subject: subject.clone(),
                kind: ChecksQuestionKind::HumanOnly,
            }),
    );
    evidence
}

/// A round to check: the items that share the pull request, the branch tip the gate passed on and the pull request with
/// its description as it is now.
pub(super) struct Reviewing<'a> {
    /// The items of the pull request, in the order of the list.
    pub(super) items: &'a [ItemId],
    /// The branch that is ready, in the lead's worktree.
    pub(super) ready: &'a Ready,
    /// The branch of the pull request: its head on `origin` is the pushed head the checks judge pushed commits by.
    pub(super) branch: &'a BranchName,
    /// The pull request the round goes to.
    pub(super) pr: PrNumber,
    /// The description of the pull request.
    pub(super) description: &'a str,
}

/// What the checks ask the owner to do about a round they hold back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Held {
    /// The round waits on a question that is open, and nothing is to be done.
    Waiting,
    /// The round waits for the test census of its commits, which runs in the background, and nothing is to be done:
    /// the harness owes it, not the human (#1069).
    Census,
    /// The round waits for the report of a worker's checklist on its diff, and nothing is to be done: the worker reads
    /// the diff, and the report comes to the lead.
    Checklist,
    /// The lead is woken: to be sent back with the reasons, or to put the question to the human.
    WakeLead,
    /// An item's produced task list is missing or refused by `check_like_run`: send the lead back with `text` once per
    /// `tip`.
    ProducedList {
        /// The branch tip whose produced task list failed.
        tip: CommitId,
        /// The error text appended verbatim to the lead's next run prompt.
        text: String,
    },
    /// The lead was woken to put the question and did not: the human is told so directly.
    Notify,
}

/// Where the question the checks wait on is.
enum Asking {
    /// The human has not answered.
    Open,
    /// The question was answered; the questions file is here, and `by` is who answered.
    Answered {
        /// The questions file.
        file: PathBuf,
        /// Who answered.
        by: DecidedBy,
    },
    /// The lead has not put the question yet; `ran` is whether it ran since the question was written.
    NotYet {
        /// Whether the lead started a run since.
        ran: bool,
    },
}

impl Owner {
    /// Keeps authored remote disclosures and the current lead contribution visible to the checks.
    async fn written_description(&self, site: Site<'_>, reviewing: &Reviewing<'_>) -> Result<String, PublishError> {
        let Site { pulls, team, lead } = site;
        let header = self.harness_text_of(pulls, team, &lead.repo, reviewing.items, &reviewing.ready.record)?;
        let fresh = self
            .pull_text_of(pulls, team, lead, reviewing.items, &reviewing.ready.record)
            .await?;
        Ok([
            crate::daemon::pr::description::checks_description(&authored(reviewing.description, &header.body)),
            crate::daemon::pr::description::checks_description(&authored(&fresh.body, &header.body)),
        ]
        .join("\n\n"))
    }

    /// Checks the round of `reviewing`; `None` when the review may start, and what to do when it may not.
    ///
    /// # Errors
    /// [`PublishError`] when git, the record, the questions or a text of the checks fail: the publication is tried again.
    pub(super) async fn check_before_review(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let lead = site.lead;
        let Some(rules) = self
            .parts
            .settings
            .config
            .repo(&lead.repo)
            .and_then(|repo| repo.checks.clone())
        else {
            return Ok(None);
        };
        // A lead the checks have not seen has no record: the empty one is what it holds.
        let mut record = self
            .parts
            .store
            .load_checks_record(&lead.task)
            .await?
            .unwrap_or_default();
        if let Some(asked) = record.asked.clone() {
            match self.where_is(&lead.task, &asked)? {
                Asking::Open => return Ok(Some(Held::Waiting)),
                Asking::NotYet { ran: false } => return Ok(Some(Held::WakeLead)),
                Asking::NotYet { ran: true } if asked.relays >= MAX_RELAYS => return Ok(Some(Held::Notify)),
                Asking::NotYet { ran: true } => {
                    record.asked = Some(Asked {
                        relays: asked.relays.saturating_add(1),
                        at: now,
                        ..asked
                    });
                    self.parts.store.save_checks_record(&lead.task, &record).await?;
                    return Ok(Some(Held::WakeLead));
                }
                Asking::Answered { file, by } => {
                    self.take_answer(site, reviewing, &mut record, &asked, &file, by)
                        .await?;
                }
            }
        }
        let Some((gathered, assessed)) = self.assess_round(site, reviewing, &mut record, &rules).await? else {
            return Ok(Some(Held::Census));
        };
        let Assessed {
            issues,
            settled,
            lifted,
            ..
        } = assessed;
        // What the human refused about a file keeps the round back until the team undoes it; what they refused about a
        // commit holds nothing back, because the team cannot undo a commit.
        let refused: Vec<Subject> = record
            .refused_of(reviewing.items)
            .into_iter()
            .filter(|subject| !matches!(subject, Subject::Commit { .. }))
            .collect();
        let policy = ChecksPolicy::new(self.parts.settings.config_for(&lead.repo).review());
        let checking = Checking::after(record.passes_of(reviewing.items));
        let step = checking.conclude_with_commits(&issues, &refused, CommitsLeft::asking(settled.ask.len()), policy);
        log_decision(
            "conclude_checks",
            &format!(
                "pr={}, issues={}, refused={}, lifted={}",
                reviewing.pr,
                issues.len(),
                refused.len(),
                lifted.len()
            ),
            &format!("{step:?}"),
        );
        match step {
            ChecksStep::StartReviews => Ok(None),
            ChecksStep::BackToTeam { pass } => {
                let told = told_to_team(&refused, &issues);
                let back = Back {
                    issues: &issues,
                    told: &told,
                    pass,
                    policy,
                };
                self.send_back_for_checks(site, reviewing, &mut record, &back, now)
                    .await
            }
            ChecksStep::AskHuman { reason } => {
                let asking = Putting {
                    issues,
                    findings: settled.ask,
                    facts: &gathered.facts,
                };
                self.put_question(site, reviewing, &mut record, asking, (reason, checking.passes()), now)
                    .await
            }
        }
    }

    /// What the checks find in the round of `reviewing`, with what the human and the task list allowed taken away.
    async fn assess_round(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        record: &mut ChecksRecord,
        rules: &agent_core::config::Checks,
    ) -> Result<Option<(Gathered, Assessed)>, PublishError> {
        let lead = site.lead;
        let written = self.written_description(site, reviewing).await?;
        let Some(gathered) = self.gather(lead, reviewing, &written).await? else {
            return Ok(None);
        };
        let team_allowances = self
            .parts
            .state
            .find_task(&lead.task)
            .ok_or(PublishError::Lost)?
            .team
            .allowances()
            .to_vec();
        // A file the human allowed before the findings about commits had a subject of their own covers the commits that
        // were in the round then: they are kept as they are before the file's allowance may be taken back.
        let bounded = record.bound_old_answers(reviewing.items, &reviewing.ready.tip);
        let first = judge(&gathered, rules, record, reviewing.items, &team_allowances);
        if migrate(record, reviewing.items, &first) || bounded {
            self.parts.store.save_checks_record(&lead.task, record).await?;
        }
        // A refused file that the team changed again after the refusal is an ordinary finding once more: what the first
        // look kept about the commits it covered stays, and the human is asked about the file and its new commits.
        if !first.lifted.is_empty() {
            record.lift_refused(reviewing.items, &first.lifted);
            self.parts.store.save_checks_record(&lead.task, record).await?;
        }
        self.revoke_changed_allowances(site, reviewing, record, &gathered)
            .await?;
        let assessed = Assessed {
            lifted: first.lifted,
            ..judge(&gathered, rules, record, reviewing.items, &team_allowances)
        };
        Ok(Some((gathered, assessed)))
    }

    /// Sends the round back to its lead with what `back` says.
    async fn send_back_for_checks(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        record: &mut ChecksRecord,
        back: &Back<'_>,
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let Site { pulls, team, lead } = site;
        let Back {
            issues,
            told,
            pass,
            policy,
        } = *back;
        let text = team_message(pulls.checks(), reviewing.pr, pass, policy.check_passes, issues, told)?;
        record.send_back(reviewing.items, pass.get());
        record.sent = Some(Sent {
            at: now,
            pass: pass.get(),
            of: policy.check_passes,
            text,
        });
        self.parts.store.save_checks_record(&lead.task, record).await?;
        let lines = issue_lines(pulls, issues)?;
        self.record_checked(
            team,
            reviewing,
            lines,
            CheckOutcome::SentBack {
                pass,
                of: policy.check_passes,
            },
        );
        tracing::info!(
            event = agent_core::log::LogEvent::ChecksDecided.as_str(),
            outcome = "sent_back",
            team = %team,
            pr = %reviewing.pr,
            pass = pass.get(),
            issues = issues.len(),
            "the checks send the round back to the team"
        );
        Ok(Some(Held::WakeLead))
    }

    /// Takes the answer to the questions of the checks: what `by` allowed and what they refused is kept for the items.
    async fn take_answer(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        record: &mut ChecksRecord,
        asked: &Asked,
        file: &std::path::Path,
        by: DecidedBy,
    ) -> Result<(), PublishError> {
        let Site { pulls, team, lead } = site;
        let loaded = questions::read(file).await?;
        let decided = grouped_decisions(&asked.subjects, &loaded.file)?;
        record.answered(&asked.items, &decided.allowed, &decided.refused, by);
        self.parts.store.save_checks_record(&lead.task, record).await?;
        tracing::info!(
            event = agent_core::log::LogEvent::ChecksDecided.as_str(),
            outcome = "human_answered",
            team = %team,
            allowed = decided.allowed.len(),
            refused = decided.refused.len(),
            "the human answered the questions of the checks"
        );
        if !decided.allowed.is_empty() {
            let allowed = decided
                .allowed
                .iter()
                .map(|subject| named(pulls.checks(), subject))
                .collect::<Result<Vec<String>, _>>()?;
            self.record_checked(team, reviewing, allowed, CheckOutcome::Allowed);
        }
        Ok(())
    }

    /// Writes the questions that name the `issues` for the lead to put to the human, and keeps what the checks wait on.
    async fn put_question(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        record: &mut ChecksRecord,
        asking: Putting<'_>,
        (reason, passes): (AskReason, u32),
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let Site { pulls, team, lead } = site;
        let Putting {
            mut issues,
            findings,
            facts,
        } = asking;
        let number = self
            .parts
            .state
            .find_task(&lead.task)
            .and_then(|found| next_number(found.member))
            .ok_or(PublishError::QuestionNumbers)?;
        // A question about the commits alone spends and restarts no pass of the team: they were never the team's to settle.
        let covers = if reason == AskReason::PassesUsed
            || (!issues.is_empty() && issues.iter().all(|issue| issue.judge() == Judge::Human))
        {
            Covers::Everything
        } else {
            Covers::HumanPart
        };
        issues.retain(|issue| covers == Covers::Everything || issue.judge() == Judge::Human);
        let commits = self.commit_question(reviewing, record, &findings, facts).await?;
        let asked = questions_with_commits(pulls.checks(), team, &lead.task, &issues, &commits, reason, passes)?;
        let rendered = asked.file.render();
        let file = self.parts.store.home().questions_file(&lead.task, number);
        super::super::question_files::set_aside_stray(self.parts.store.home(), &lead.task, number, &rendered).await?;
        replace_text_file(&file, &rendered, QUESTIONS_FILE_MODE).await?;
        super::super::question_files::keep_as_asked(
            self.parts.store.home(),
            &lead.task,
            number,
            &rendered,
            now,
            QUESTIONS_FILE_MODE,
        )
        .await?;
        record.sent = None;
        record.basis = Some(Basis {
            head: reviewing.ready.tip.clone(),
            covers,
        });
        // Preserve the old record bytes when no supervisor is configured.
        record.question_issues = if self.parts.settings.config.supervisors().is_empty() {
            Vec::new()
        } else {
            question_issues(&issues, &asked.subjects)
        };
        record.asked = Some(Asked {
            number,
            at: now,
            items: reviewing.items.to_vec(),
            subjects: asked.subjects,
            relays: 0,
        });
        self.parts.store.save_checks_record(&lead.task, record).await?;
        let mut lines = issue_lines(pulls, &issues)?;
        for note in &commits.notes {
            lines.push(named(pulls.checks(), &note.finding.subject())?);
        }
        self.record_checked(
            team,
            reviewing,
            lines,
            CheckOutcome::AskedHuman {
                reason,
                question: number,
            },
        );
        tracing::info!(
            event = agent_core::log::LogEvent::ChecksDecided.as_str(),
            outcome = "asked_human",
            team = %team,
            pr = %reviewing.pr,
            ?reason,
            issues = issues.len(),
            commits = commits.notes.len(),
            "the checks ask the human about the round"
        );
        Ok(Some(Held::WakeLead))
    }

    /// What the human is shown about the `findings` about commits, and what was settled for the items before.
    async fn commit_question(
        &self,
        reviewing: &Reviewing<'_>,
        record: &ChecksRecord,
        findings: &[CommitFinding],
        facts: &RoundFacts,
    ) -> Result<CommitQuestion, PublishError> {
        if findings.is_empty() {
            return Ok(CommitQuestion::default());
        }
        let ids: Vec<_> = findings.iter().map(|finding| finding.commit.clone()).collect();
        let authors = reviewing.ready.git.commit_authors(&ids).await?;
        let notes = findings
            .iter()
            .map(|finding| commits::describe(finding, facts, &authors))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CommitQuestion {
            notes,
            before: record.allowed_of(reviewing.items),
        })
    }

    /// Hands the history the issues the checks found at the head under review, and what followed.
    fn record_checked(&self, team: &TeamId, reviewing: &Reviewing<'_>, issues: Vec<String>, outcome: CheckOutcome) {
        self.record_event(
            team,
            self.rounds_of_items(team, reviewing.items),
            HistoryEvent::Checked {
                pr: Some(reviewing.pr),
                head: reviewing.ready.tip.clone(),
                issues,
                outcome,
            },
        );
    }

    /// `description`, the description of the pull request of the branch `ready` of `lead`, with the section that lists
    /// the `TEST-FIX:` commits of the round as it is now: added, replaced, or taken out when the round has none.
    pub(super) async fn disclosed(
        &self,
        lead: &Lead,
        ready: &Ready,
        description: &str,
        base: Option<CommitId>,
    ) -> Result<String, PublishError> {
        let round = if let Some(base) = base {
            self.round_facts_at((&lead.repo, base), &ready.git, &ready.tip, description)
                .await?
        } else {
            self.round_facts_of(&lead.repo, &ready.git, &ready.tip, description)
                .await?
        };
        Ok(with_section(
            description,
            test_fix_section(&round.facts.commits).as_deref(),
        ))
    }

    /// The facts of the round from the base branch of `repo` to `head`, whose pull request is described as `description`,
    /// with the merge base they start from. The merge base and the git facts are computed once per pair of commits while
    /// the daemon runs; a failed git call is not kept, so the next look tries it again.
    async fn round_facts_of(
        &self,
        repo: &RepoName,
        git: &Git,
        head: &CommitId,
        description: &str,
    ) -> Result<RoundOf, PublishError> {
        let base = self.base_branch(repo)?;
        let base_tip = self.base_tip(repo, git, &base).await?;
        self.round_facts_at((repo, base_tip), git, head, description).await
    }

    /// Measures disclosures against the immutable remote base already resolved for this decision.
    async fn round_facts_at(
        &self,
        (repo, base_tip): (&RepoName, CommitId),
        git: &Git,
        head: &CommitId,
        description: &str,
    ) -> Result<RoundOf, PublishError> {
        let pair = (repo.clone(), base_tip.clone(), head.clone());
        let merge_base = if let Some(found) = self.git_memo.merge_bases.get(&pair) {
            found
        } else {
            // The merge base is computed from the commit the key names, not from the branch, which may move meanwhile.
            let (_, base_tip, _) = &pair;
            let computed = git
                .merge_base(&Revision::Commit(base_tip.clone()), &Revision::Commit(head.clone()))
                .await?;
            self.git_memo.merge_bases.insert(pair, computed.clone());
            computed
        };
        let range = (repo.clone(), merge_base.clone(), head.clone());
        let facts = if let Some(found) = self.git_memo.round_facts.get(&range) {
            found
        } else {
            let computed = git.round_git_facts(&merge_base, head).await?;
            self.git_memo.round_facts.insert(range, computed.clone());
            computed
        };
        Ok(RoundOf {
            base_tip,
            merge_base,
            facts: facts.with_description(description),
        })
    }

    /// What git says about the round of `reviewing`, whose pull request somebody described as `description`.
    async fn gather(
        &mut self,
        lead: &Lead,
        reviewing: &Reviewing<'_>,
        description: &str,
    ) -> Result<Option<Gathered>, PublishError> {
        let git = &reviewing.ready.git;
        let tip = &reviewing.ready.tip;
        let RoundOf {
            base_tip,
            merge_base,
            mut facts,
        } = self.round_facts_of(&lead.repo, git, tip, description).await?;
        // The harness lists the `TEST-FIX:` commits in the description itself (see `disclosed`): the round is judged with
        // the description it is about to have, not the one an agent could not edit.
        facts.description = with_section(&facts.description, test_fix_section(&facts.commits).as_deref());
        // The files with added lines, once each, whose attributes wrap over lines: their unchanged lines complete an
        // attribute that the round edits.
        let mut edited: Vec<RepoPath> = facts
            .added
            .iter()
            .filter(|line| line.path.extension().is_some_and(markers::wraps_attributes))
            .map(|line| line.path.clone())
            .collect();
        edited.dedup();
        let unchanged = git.range_unchanged_lines(&merge_base, tip, &edited).await?;
        let pushed = pushed_head(git, reviewing.branch).await?;
        let repo = self
            .parts
            .settings
            .config
            .repo(&lead.repo)
            .ok_or_else(|| PublishError::RepoGone {
                repo: lead.repo.clone(),
            })?;
        let versioned = repo.versioned_dirs.clone();
        let publication = self
            .parts
            .state
            .find_task(&lead.task)
            .ok_or(PublishError::Lost)?
            .team
            .publication();
        let settings = release::policy(repo.release.as_ref(), publication);
        let pending = self
            .pending_release_of(lead, reviewing.pr, git, &merge_base, tip)
            .await?;
        let (candidates, release) = match settings {
            Some(settings) => {
                let (dirs, inputs) = release_inputs(
                    git,
                    &merge_base,
                    tip,
                    settings,
                    &facts.files,
                    &versioned,
                    pending.as_ref(),
                )
                .await?;
                (dirs, Some(inputs))
            }
            None => (versions::version_candidates(&versioned, &facts.files), None),
        };
        let versions = git.crate_versions(&merge_base, tip, &candidates).await?;
        let target = git
            .target_versions(&Revision::Commit(base_tip.clone()), &candidates)
            .await?;
        let Some(removed) = self.removed_tests_of(&lead.task, &lead.repo, &merge_base, tip)? else {
            return Ok(None);
        };
        Ok(Some(Gathered {
            facts,
            pushed,
            unchanged,
            versioned,
            versions,
            release,
            target,
            removed,
            bases: Box::new(RoundBases { base_tip, merge_base }),
        }))
    }

    /// The tests that `base` lists and `tip` does not, when the repository's census is `nextest`; empty otherwise.
    ///
    /// The listings come from the gate service's cache or from a listing it makes now (see `census.rs` in the gate module).
    ///
    /// # Errors
    /// [`PublishError::Path`] when the task's worktree is not a path, [`PublishError::Census`] when a listing fails.
    fn removed_tests_of(
        &mut self,
        task: &TaskId,
        repo: &RepoName,
        base: &CommitId,
        tip: &CommitId,
    ) -> Result<Option<Vec<String>>, PublishError> {
        if self.parts.settings.config.verify().census() != Census::Nextest {
            return Ok(Some(Vec::new()));
        }
        let queue = self
            .gate
            .as_ref()
            .and_then(GateQueue::census)
            .ok_or_else(|| PublishError::Census {
                commit: base.clone(),
                source: Box::new(crate::daemon::gate::GateError::CensusStopped),
            })?;
        let path = self.parts.store.home().worktree_dir(repo, task);
        let source = path
            .to_str()
            .ok_or_else(|| PublishError::Path {
                path: path.clone(),
                source: None,
            })
            .and_then(|text| {
                AbsolutePath::from_str(text).map_err(|error| PublishError::Path {
                    path: path.clone(),
                    source: Some(error),
                })
            })?;
        self.census_checks.get_or_start(
            queue.clone(),
            source,
            (task.clone(), base.clone(), tip.clone()),
            &self.shutdown,
        )
    }

    /// The release commit in force on the branch of a round and the commit it was made on; `None` when the branch has no
    /// release commit or its last one was reverted.
    ///
    /// # Errors
    /// [`PublishError::Git`] when commits cannot be read; [`PublishError::Lost`] when the release commit is not listed in
    /// `base..tip` any more, although it was found there a moment ago.
    async fn pending_release_of(
        &self,
        lead: &Lead,
        pr: PrNumber,
        git: &Git,
        base: &CommitId,
        tip: &CommitId,
    ) -> Result<Option<PendingRelease>, PublishError> {
        let commits = self.release_commits(lead, pr, git, base, tip).await?;
        let Some(release) = pending_release(&commits).cloned() else {
            return Ok(None);
        };
        // Oldest first: the commit listed before the release commit is its parent, since a release commit has one parent.
        let mut before = base.clone();
        for commit in git.subjects_between(base, tip).await? {
            if commit.commit == release {
                return Ok(Some(PendingRelease { release, before }));
            }
            before = commit.commit;
        }
        Err(PublishError::Lost)
    }

    /// Takes back the allowances for files that the round changed after the human allowed them: the checks ask about them
    /// again. An allowance with no head is one an earlier daemon recorded, and holds.
    async fn revoke_changed_allowances(
        &self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        record: &mut ChecksRecord,
        gathered: &Gathered,
    ) -> Result<(), PublishError> {
        let at_heads = record.allowed_at_of(reviewing.items);
        let tip = &reviewing.ready.tip;
        let mut stale: Vec<Subject> = Vec::new();
        let mut heads: Vec<&agent_core::state::CommitId> = Vec::new();
        for head in at_heads.values() {
            if head != tip && !heads.contains(&head) {
                heads.push(head);
            }
        }
        for head in heads {
            let changed = match reviewing.ready.git.range_changes(head, tip).await {
                Ok(files) => Some(files),
                Err(error) => {
                    // What changed since cannot be told (the head may be gone after a rebase): the allowances of that head
                    // are taken back and asked about again, which is the safe side.
                    tracing::warn!(
                        event = agent_core::log::LogEvent::ChecksDecided.as_str(),
                        outcome = "allowance_head_unreadable",
                        %head,
                        error = %agent_runtime::process::error_chain(&error),
                        "the checks cannot tell what changed since the human allowed"
                    );
                    None
                }
            };
            let since_versions = match &changed {
                None => Vec::new(),
                Some(files) => {
                    let candidates = versions::version_candidates(&gathered.versioned, files);
                    match reviewing.ready.git.crate_versions(head, tip, &candidates).await {
                        Ok(found) => found,
                        Err(error) => {
                            // What versions changed since cannot be told: fall back to the ordinary allowance check.
                            tracing::warn!(
                                event = agent_core::log::LogEvent::ChecksDecided.as_str(),
                                outcome = "allowance_versions_unreadable",
                                %head,
                                error = %agent_runtime::process::error_chain(&error),
                                "the checks cannot tell the crate versions since the human allowed"
                            );
                            Vec::new()
                        }
                    }
                }
            };
            for (path, granted) in &at_heads {
                if granted != head {
                    continue;
                }
                let taken_back = match &changed {
                    None => true,
                    Some(files) => {
                        let mut taken_back = false;
                        for file in files.iter().filter(|file| {
                            file.path == *path
                                || matches!(&file.change, agent_core::decide::checks::Change::Renamed { from } if from == path)
                        }) {
                            if !versions::version_only_manifest_change(file, &since_versions)
                                && !allowance_holds_since(&reviewing.ready.git, gathered, head, tip, file).await
                            {
                                taken_back = true;
                                break;
                            }
                        }
                        taken_back
                    }
                };
                if taken_back {
                    stale.push(Subject::Path(path.clone()));
                }
            }
        }
        if stale.is_empty() {
            return Ok(());
        }
        record.revoke(reviewing.items, &stale);
        self.parts.store.save_checks_record(&site.lead.task, record).await?;
        Ok(())
    }

    /// Where the question `asked` of the lead `task` is.
    fn where_is(&self, task: &TaskId, asked: &Asked) -> Result<Asking, PublishError> {
        let found = self.parts.state.find_task(task).ok_or(PublishError::Lost)?;
        Ok(
            match found
                .member
                .questions()
                .iter()
                .find(|question| question.number() == asked.number)
            {
                Some(question) => match question.state() {
                    agent_core::state::QuestionState::Open => Asking::Open,
                    agent_core::state::QuestionState::Answered { by, .. } => Asking::Answered {
                        file: question.file().as_path().to_path_buf(),
                        by: by.clone().unwrap_or(DecidedBy::Human),
                    },
                },
                None => Asking::NotYet {
                    ran: found
                        .member
                        .runs()
                        .last()
                        .is_some_and(|run| run.started_at() >= asked.at),
                },
            },
        )
    }

    /// Does what the checks ask about the round of the team `team_id`: wakes its lead, or tells the human.
    pub(super) fn hold_round(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        lead: &Lead,
        held: Held,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        match held {
            Held::Waiting | Held::Census | Held::Checklist => Ok(()),
            Held::WakeLead => self.release(&lead.task, Why::Checks, look),
            Held::ProducedList { tip, text } => {
                self.release(&lead.task, Why::Gate(text.clone()), look)?;
                if matches!(self.reasons.get(&lead.task), Some(Why::Gate(queued)) if *queued == text) {
                    self.watch.produced_sent_back.insert((lead.task.clone(), tip.clone()));
                    tracing::info!(
                        event = agent_core::log::LogEvent::ChecksDecided.as_str(),
                        outcome = "sent_back",
                        reason = "produced_list",
                        team = %team_id,
                        task = %lead.task,
                        tip = %tip,
                        "a produced task list is missing or invalid: the round is sent back to its lead"
                    );
                }
                Ok(())
            }
            Held::Notify => {
                let announcement = Announcement::NotAsked {
                    team: team_id.clone(),
                    task: lead.task.clone(),
                };
                if !self.watch.announced.insert(announcement) {
                    return Ok(());
                }
                let now = Timestamp::now(&self.parts.clock)?;
                match self.notice_context_for(&lead.task, now, None, None) {
                    Ok(context) => match not_asked(pulls, team_id, &lead.task, &context) {
                        Ok(notification) => match self.locate(&lead.task) {
                            Ok(located) => self.notify(now, &located, &lead.task, notification),
                            Err(error) => {
                                tracing::error!(
                                    event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                                    task = %lead.task,
                                    %error,
                                    "a notification of the checks has no task to be about"
                                );
                            }
                        },
                        Err(error) => {
                            tracing::error!(
                                event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                                task = %lead.task,
                                error = %agent_runtime::process::error_chain(&error),
                                "a notification of the checks cannot be made"
                            );
                        }
                    },
                    Err(error) => {
                        tracing::error!(
                            event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                            task = %lead.task,
                            %error,
                            "a notification of the checks has no task context"
                        );
                    }
                }
                Ok(())
            }
        }
    }
}

/// What the team is sent back with.
#[derive(Clone, Copy)]
struct Back<'a> {
    /// The issues whose reasons the team is given.
    issues: &'a [Issue],
    /// What the human refused, which the team is told.
    told: &'a [Subject],
    /// Which pass of the checks this is.
    pass: std::num::NonZeroU32,
    /// How many passes the checks have.
    policy: ChecksPolicy,
}

/// What the team is told the human refused: what they refused about a file that the round still changes. A commit is no
/// part of it: the team cannot undo a commit.
fn told_to_team(refused: &[Subject], issues: &[Issue]) -> Vec<Subject> {
    refused
        .iter()
        .filter(|subject| issues.iter().any(|issue| issue.subject() == **subject))
        .cloned()
        .collect()
}

/// A round's facts with the merge base they start from.
#[derive(Debug)]
struct RoundOf {
    /// The immutable base commit used for every part of this decision.
    base_tip: CommitId,
    /// Where the round's branch left the base branch.
    merge_base: CommitId,
    /// The files, the commits, the added lines and the description of the round.
    facts: RoundFacts,
}

/// What git says about a round.
struct Gathered {
    /// The files, the commits and the added lines of the round.
    facts: RoundFacts,
    /// The head of the round's branch on `origin` when the checks run; `None` when the branch is not on `origin`.
    pushed: Option<CommitId>,
    /// The lines near the added ones that the round left as they were.
    unchanged: Vec<UnchangedLine>,
    /// The directories the repository's `versioned_dirs` names.
    versioned: PathPatterns,
    /// The versions that the directories of the round had at the merge base and have at its head.
    versions: Vec<DirVersions>,
    /// The opt-in policy and file contents, absent on the legacy path.
    release: Option<ReleaseInputs>,
    /// The versions that the same directories have at the tip of the target branch, which may have raised them since.
    target: Vec<TargetVersion>,
    /// The tests the round's merge base lists and its tip does not, by name; empty when the census is off.
    removed: Vec<String>,
    /// The base commits of the round, see [`RoundBases`].
    bases: Box<RoundBases>,
}

/// The base commits of a round: the immutable base the round was judged against and where its branch left it. Boxed in
/// [`Gathered`], which the checks hold across their awaits: two commit ids inline would enlarge that future.
struct RoundBases {
    /// The immutable base commit used for every part of the decision, see [`RoundOf::base_tip`].
    base_tip: CommitId,
    /// Where the round's branch left the base branch, see [`RoundOf::merge_base`].
    merge_base: CommitId,
}

/// The owned release inputs gathered before the pure round decision.
struct ReleaseInputs {
    /// Validated repository settings.
    settings: agent_core::config::Release,
    /// The directories with a versioned manifest at either end of the round.
    dirs: Vec<RepoPath>,
    /// The files the full release checks judge: the round's, or only the commits before its release commit in force.
    files: Vec<FileChange>,
    /// Changed release files at both ends of `files`.
    texts: Vec<ReleaseText>,
    /// Changed release files between the release commit in force and the tip: only their reserved lines are judged.
    after: Vec<ReleaseText>,
}

/// The release commit in force on the branch of a round, and the commit it was made on.
struct PendingRelease {
    /// The release commit the harness made, which the branch still carries.
    release: CommitId,
    /// The commit the release was made on: its parent, the state the full release checks judge.
    before: CommitId,
}

/// The release inputs of a round. With `pending`, the full release checks judge the round up to the commit its release
/// commit was made on, and only the reserved release files are judged from that release commit to the tip; the
/// directories with a versioned manifest come from the whole round.
///
/// # Errors
/// [`PublishError::Git`] when a tree, a commit or a file cannot be read.
async fn release_inputs(
    git: &Git,
    base: &CommitId,
    tip: &CommitId,
    settings: &agent_core::config::Release,
    files: &[FileChange],
    versioned: &PathPatterns,
    pending: Option<&PendingRelease>,
) -> Result<(Vec<RepoPath>, ReleaseInputs), PublishError> {
    let (dirs, texts) = release::inputs(git, base, tip, settings, files, versioned).await?;
    let Some(pending) = pending else {
        let inputs = ReleaseInputs {
            settings: settings.clone(),
            dirs: dirs.clone(),
            files: files.to_vec(),
            texts,
            after: Vec::new(),
        };
        return Ok((dirs, inputs));
    };
    let before_files = git.range_changes(base, &pending.before).await?;
    let (_, before_texts) = release::inputs(git, base, &pending.before, settings, &before_files, versioned).await?;
    let after_files = git.range_changes(&pending.release, tip).await?;
    let (_, after) = release::inputs(git, &pending.release, tip, settings, &after_files, versioned).await?;
    let inputs = ReleaseInputs {
        settings: settings.clone(),
        dirs: dirs.clone(),
        files: before_files,
        texts: before_texts,
        after,
    };
    Ok((dirs, inputs))
}

/// What the checks find in a round, told apart by whom they wait for.
struct Assessed {
    /// The issues the team and the human are still to settle, without what the human allowed.
    issues: Vec<Issue>,
    /// The findings about commits: what the human is still to be asked, and what an earlier allowance covers.
    settled: Settled,
    /// The subjects of the findings that a file the human refused before commits had subjects covers.
    inherited_refused: Vec<Subject>,
    /// The refused files that a commit made after the refusal changed: their refusal is lifted.
    lifted: Vec<RepoPath>,
}

/// What a question is put about.
struct Putting<'a> {
    /// The issues the question names.
    issues: Vec<Issue>,
    /// The findings about commits the question names.
    findings: Vec<CommitFinding>,
    /// The facts of the round, which describe the commits.
    facts: &'a RoundFacts,
}

/// What the checks find in the round `gathered`, without what the human allowed for `items` in `record` and what the task
/// list allows beforehand in `allowances`.
fn judge(
    gathered: &Gathered,
    rules: &agent_core::config::Checks,
    record: &ChecksRecord,
    items: &[ItemId],
    allowances: &[agent_core::task_allowance::TaskAllowance],
) -> Assessed {
    let mut found = commits::split(assess_pushed(
        rules,
        &gathered.facts,
        &gathered.unchanged,
        &[],
        gathered.pushed.as_ref(),
    ));
    let release = gathered.release.as_ref().map(|inputs| ReleaseRound {
        settings: &inputs.settings,
        texts: &inputs.texts,
    });
    let files = gathered
        .release
        .as_ref()
        .map_or(&gathered.facts.files, |inputs| &inputs.files);
    found.rest.extend(version_or_release_issues(
        &VersionRound {
            versioned: &gathered.versioned,
            rules,
            files,
            versions: &gathered.versions,
            target: &gathered.target,
        },
        release.as_ref(),
    ));
    if let Some(inputs) = &gathered.release {
        found
            .rest
            .extend(reserved_release_issues(&inputs.settings, &inputs.dirs, &inputs.after));
    }
    found.rest.extend(removed_test_issues(&gathered.removed));
    let human_only = record.human_only_of(items);
    let allowed_for_all: Vec<Subject> = record
        .allowed_of(items)
        .into_iter()
        .filter(|subject| !human_only.contains(subject))
        .collect();
    let issues = found
        .rest
        .into_iter()
        .filter(|issue| !is_version_only_protected(issue, &gathered.facts.files, &gathered.versions))
        .filter(|issue| !allowed_for_all.contains(&issue.subject()))
        // An allowance given to a question about the human's part covers the issues the human alone may allow.
        .filter(|issue| !(issue.judge() == Judge::Human && human_only.contains(&issue.subject())))
        .filter(|issue| issue.allowed_beforehand(allowances).is_none())
        .collect();
    let allowed = record.allowed_of(items);
    let refused = record.refused_of(items);
    let covered = record.covered_at_of(items);
    let heads = record.allowed_at_of(items);
    let paths: BTreeMap<RepoPath, Option<CommitId>> = allowed_for_all
        .iter()
        .filter_map(|subject| match subject {
            Subject::Path(path) => Some((path.clone(), heads.get(path).or_else(|| covered.get(path)).cloned())),
            Subject::NoTests | Subject::CodeBeforeRed | Subject::Commit { .. } | Subject::RemovedTest { .. } => None,
        })
        .collect();
    let refused_paths: BTreeMap<RepoPath, Option<CommitId>> = refused
        .iter()
        .filter_map(|subject| match subject {
            Subject::Path(path) => Some((path.clone(), covered.get(path).cloned())),
            Subject::NoTests | Subject::CodeBeforeRed | Subject::Commit { .. } | Subject::RemovedTest { .. } => None,
        })
        .collect();
    let lifted = commits::lifted_refusals(&found.commits, &gathered.facts, &refused_paths);
    let by_refusal = commits::inherit_refusals(found.commits, &gathered.facts, &refused_paths);
    let settled = commits::settle(
        by_refusal.remaining,
        &gathered.facts,
        &Said {
            allowed: &allowed,
            refused: &refused,
            paths: &paths,
            task_list: allowances,
        },
    );
    Assessed {
        issues,
        settled,
        inherited_refused: by_refusal.refused,
        lifted,
    }
}

/// Whether `issue` is a protected-file change on a versioned crate's manifest whose diff only changes its version.
fn is_version_only_protected(issue: &Issue, files: &[FileChange], versions: &[versions::DirVersions]) -> bool {
    let Issue::ProtectedChanged { path, .. } = issue else {
        return false;
    };
    files
        .iter()
        .find(|file| file.path == *path)
        .is_some_and(|file| versions::version_only_manifest_change(file, versions))
}

/// Records what a file the human allowed or refused before commits had subjects covers: the commits that are in the round
/// now, as subjects of their own (the head up to which an answer with no head covers was bounded before, see
/// [`ChecksRecord::bound_old_answers`]). Whether anything was recorded.
fn migrate(record: &mut ChecksRecord, items: &[ItemId], assessed: &Assessed) -> bool {
    let allowed = &assessed.settled.inherited;
    let refused = &assessed.inherited_refused;
    if allowed.is_empty() && refused.is_empty() {
        return false;
    }
    record.allow(items, allowed, DecidedBy::Human);
    record.keep_refused(items, refused);
    true
}

/// The `issues` in words, a line each, as the history keeps them.
fn issue_lines(pulls: &Pulls, issues: &[Issue]) -> Result<Vec<String>, PublishError> {
    Ok(issues
        .iter()
        .map(|issue| reason(pulls.checks(), issue))
        .collect::<Result<Vec<String>, _>>()?)
}

/// The notification that the lead `task` of `team` did not put the question of the checks to the human.
fn not_asked(
    pulls: &Pulls,
    team: &TeamId,
    task: &TaskId,
    context: &NoticeContext<'_>,
) -> Result<Notification, PublishError> {
    let values = Variables::new()
        .with("team", team.as_str())?
        .with("task", task.as_str())?;
    let rendered = pulls
        .checks()
        .render(agent_core::prompt::ChecksPrompt::NoticeNotAsked, &values)
        .map_err(crate::daemon::checks::ChecksTextError::from)?;
    Ok(layout_notification(NoticeKind::NotAsked, context, &rendered)?)
}

/// Whether the allowance of a file that the change `file` touched since `head` still holds, see [`allowance_status`]. When
/// the lines cannot be read, the allowance is taken back, as it is when the head cannot be read: asking again is the safe side.
async fn allowance_holds_since(
    git: &Git,
    gathered: &Gathered,
    head: &CommitId,
    tip: &CommitId,
    file: &FileChange,
) -> bool {
    match allowance_status(git, gathered, head, tip, file).await {
        Ok(holds) => holds,
        Err(error) => {
            tracing::warn!(
                event = agent_core::log::LogEvent::ChecksDecided.as_str(),
                outcome = "allowance_lines_unreadable",
                %head,
                path = %file.path,
                error = %agent_runtime::process::error_chain(&error),
                "the checks cannot tell the lines changed since the human allowed"
            );
            false
        }
    }
}

/// Whether the allowance of `file`, given at `head`, holds at `tip`: first by [`allowance_holds`], which only a pure gain of
/// lines satisfies. A modified text file that took lines out of `main` also keeps it while it takes out no base line beyond
/// the ones at `head` and weakens no test ([`allowance_kept`]).
async fn allowance_status(
    git: &Git,
    gathered: &Gathered,
    head: &CommitId,
    tip: &CommitId,
    file: &FileChange,
) -> Result<bool, GitError> {
    let added = git
        .range_added_lines(head, tip, std::slice::from_ref(&file.path))
        .await?;
    let texts: Vec<&str> = added.iter().map(|line| line.text.as_str()).collect();
    if allowance_holds(file, &texts) {
        return Ok(true);
    }
    if !matches!((&file.change, file.lines), (Change::Modified, Lines::Text { .. })) {
        return Ok(false);
    }
    // The base lines the file lost at `head` are those of the base as it was merged with `head`, and the ones it loses now
    // those of the round's current merge base: each side is read against the base its own round had.
    let merge_base_at_head = git
        .merge_base(
            &Revision::Commit(gathered.bases.base_tip.clone()),
            &Revision::Commit(head.clone()),
        )
        .await?;
    let at_allowance = lines_taken_out(git, head, &merge_base_at_head, &file.path).await?;
    let now = lines_taken_out(git, tip, &gathered.bases.merge_base, &file.path).await?;
    let at_allowance: Vec<&str> = at_allowance.iter().map(String::as_str).collect();
    let now: Vec<&str> = now.iter().map(String::as_str).collect();
    Ok(allowance_kept(&at_allowance, &now, &texts))
}

/// The text of the lines of `base` that `at` no longer has in `path`: the base lines a round took out of the file.
async fn lines_taken_out(git: &Git, at: &CommitId, base: &CommitId, path: &RepoPath) -> Result<Vec<String>, GitError> {
    let lines = git.range_added_lines(at, base, std::slice::from_ref(path)).await?;
    Ok(lines.into_iter().map(|line| line.text).collect())
}

/// The head of `branch` on `origin` as the checks see it, read from the remote-tracking ref without fetching: `None` when
/// the branch is not on `origin`, the pushed head the checks judge pushed commits by.
///
/// # Errors
/// [`PublishError`] when git cannot read the ref for another reason than the branch being missing.
async fn pushed_head(git: &Git, branch: &BranchName) -> Result<Option<CommitId>, PublishError> {
    match git.rev_parse(&Revision::RemoteBranch(branch.clone())).await {
        Ok(head) => Ok(Some(head)),
        Err(GitError::UnknownRevision { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

mod release;

#[cfg(test)]
#[path = "tests/census.rs"]
mod census_tests;
