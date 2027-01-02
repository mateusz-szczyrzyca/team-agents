//! Publishing: pushing the branch of the lead, opening or updating its pull request, and putting the items in review.

use agent_core::config::RepoName;
use agent_core::decide::fix::{Answers, Budget, Progress, Step, fix_step};
use agent_core::decide::publish::{GateHold, GateStep, HarnessGate, Waiting, gate_step};
use agent_core::decide::round::{RoundEvent, RoundPolicy, RoundState, Stage};
use agent_core::decide::wait::Obligation;
use agent_core::history::{CheckpointCause, HistoryEvent};
use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::daemon::pr::description::RequestWithSummary;
use agent_core::config::PublicationMode;
use agent_core::config::StageName;
use agent_core::config::default_size_exclude;
use agent_core::ids::{AgentName, BranchName, ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::{EventKind, Failure, Reply};
use agent_core::repo_path::PathPatterns;
use agent_core::state::{
    CommitId, Completion, Findings, GateRecord, ItemPhase, MergeReceipt, PullRequest, RoundLife, Team, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{DelegationStatus, TaskRequest};
use agent_runtime::git::{CheckedTip, Foreign, Git, GitError, OtherItem, OtherStage, Revision, TreeState};
use agent_runtime::github::{NewPullRequest, PullRequestUpdate, PullState, Readiness, RemotePullRequest, RepoSlug};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use crate::daemon::team::Why;

use super::super::teams::Look;
use crate::daemon::pr::{
    Joining, Publication, Publish, holder_reported_done, plan_publications, publisher_of_pr, pull_text, team_branch,
    wants_part_head,
};

use super::super::{Owner, OwnerError};
use crate::daemon::merge::count;

use super::checks::{Held, Reviewing};
use super::{Announcement, AutopilotNotice, Lead, PublishError, Pulls};

/// Refreshes only links attributable to the origin used by this publication. `origin` is what reading the origin URL
/// came to; a failed read is told in the log and leaves the text unchanged.
fn refresh_harness_files(origin: &Result<String, GitError>, description: &str, harness: &str) -> String {
    let repository = match origin {
        Ok(origin) => RepoSlug::from_remote_url(origin).map_err(|error| error_chain(&error)),
        Err(error) => Err(error_chain(error)),
    };
    match repository {
        Ok(slug) => {
            let url = format!("https://github.com/{}/{}", slug.owner(), slug.name());
            crate::daemon::checks::unlinked_harness_files_in_repository(description, harness, &url)
        }
        Err(error) => {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                error = %error,
                "cannot determine origin for refreshing file links: text is sent unchanged"
            );
            description.to_owned()
        }
    }
}

/// How many times in a row a lead is sent back because the gate has not passed at the tip of its branch; after that the
/// human is told.
pub(super) const GATE_SEND_BACKS: u32 = 3;

/// A gate the harness runs by itself, for a lead that was done without one at the tip of its branch.
#[derive(Debug)]
pub(super) enum OwnGate {
    /// It waits or runs.
    Running {
        /// The tip it was started for.
        tip: CommitId,
        /// Whether it is run once more after a gate had not passed at that tip.
        retry: bool,
        /// Where the gate service answers when it is over.
        answer: oneshot::Receiver<Result<Reply, Failure>>,
    },
    /// It ran: the record says what it found.
    Ran {
        /// The tip it was started for.
        tip: CommitId,
        /// Whether it was run once more after a gate had not passed at that tip.
        retry: bool,
    },
}

/// Where the harness's own gate for the tip of a lead's branch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Own {
    /// None ran for this tip, or the one that was started could not run.
    NotRun,
    /// One waits or runs; it may be for an earlier tip.
    Running,
    /// One ran for this tip.
    Ran {
        /// Whether it was run once more after a gate had not passed at the tip.
        retry: bool,
    },
}

/// How long a branch that could not be published is left alone before the next attempt.
pub(super) const PUBLISH_BACKOFF: time::Duration = time::Duration::seconds(60);

/// Where a publication is made: the autopilot, the team and its lead.
#[derive(Clone, Copy)]
pub(super) struct Site<'a> {
    /// The autopilot.
    pub(super) pulls: &'a Pulls,
    /// The team.
    pub(super) team: &'a TeamId,
    /// The lead of the team.
    pub(super) lead: &'a Lead,
}

/// The tip of the branch of an item, and whether the lead's worktree has that tip out.
pub(super) struct ItemTip {
    /// The commit the branch of the item points at.
    pub(super) tip: CommitId,
    /// Whether the worktree's `HEAD` is that commit: only then does a gate that runs in the worktree see the item's work.
    pub(super) checked_out: bool,
}

/// A branch whose gate passed at its tip.
pub(super) struct Ready {
    /// Git in the lead's worktree.
    pub(super) git: Git,
    /// The tip of the branch.
    pub(super) tip: CommitId,
    /// What the gate recorded.
    pub(super) record: GateRecord,
}

/// What an attempt to publish a branch came to.
pub(super) enum Attempt {
    /// There is nothing to publish yet.
    Nothing,
    /// Completed member work already carried by the base can close with a merged team PR.
    InBase {
        /// Member items whose compared patches are all equivalent to the base.
        items: Vec<ItemId>,
    },
    /// Only unfinished members' items await delivery; the lead has nothing to correct.
    WaitsForMember {
        /// The items still held by members that have not reported DONE.
        items: Vec<ItemId>,
    },
    /// The pull request was opened or updated.
    Published(Published),
    /// The checks before the review hold the round back; the owner does what they ask.
    Held(Held),
    /// The lead is done and the gate has not passed at `tip`: it is sent back.
    SentBack {
        /// The tip of its branch.
        tip: CommitId,
        /// Why the gate does not count.
        hold: GateHold,
    },
    /// A fix pass claimed a fix but handed back the reviewed commit.
    Uncommitted {
        /// The unchanged reviewed commit.
        tip: CommitId,
        /// Catalog-rendered reason for the human notice.
        reason: String,
    },
    /// The lead is done, but the gate has not passed at `tip` of the item's branch and its worktree has another branch out,
    /// where the gate of the harness would not see `tip`: nothing is pushed, and the lead is sent back to the branch.
    OffBranch {
        /// The tip of the item's branch.
        tip: CommitId,
        /// The item's branch.
        branch: BranchName,
        /// What the worktree has out, as the lead is told it.
        checked_out: String,
    },
    /// The lead is done and the gate passed, but no finished branch was joined.
    NotJoined {
        /// The tip of its branch.
        tip: CommitId,
        /// The finished items, none of whose branches the tip contains.
        missing: Vec<Joining>,
    },
    /// A `PerItem` branch carries commits from another item or a merge of a branch other than the base: nothing is
    /// pushed, and the holder is sent back to clean its branch.
    ForeignCommits {
        /// The tip of the branch.
        tip: CommitId,
        /// The repository's base branch name.
        base: BranchName,
        /// The items being published on this branch.
        items: Vec<ItemId>,
        /// The foreign commits and non-base merges found.
        foreign: Foreign,
    },
}

/// Responsibilities behind a no-commit publication, before matching finished branches to its head.
#[derive(Debug, Default)]
struct NoCommitSplit {
    /// Completed members whose patches are already carried by the base.
    in_base: Vec<Joining>,
    /// Waiting members that have not reported DONE.
    undelivered: Vec<Joining>,
    /// Waiting members that reported DONE; the caller checks their branches against the publication head.
    unjoined: Vec<Joining>,
    /// Items the lead must deliver itself, including stopped or missing holders.
    own: Vec<Joining>,
}

/// Whether the text a lead is sent back with says how many times it was sent back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Count {
    /// The text names `sent` and `limit`.
    Told,
    /// The text names neither.
    Silent,
}

/// What a lead that is done is sent back to its branch with.
struct Back {
    /// Whether its text names how often the lead was sent back.
    count: Count,
    /// The text it is given.
    prompt: AutopilotPrompt,
    /// The variables of that text that say what is wrong, beside the branch and the count: each its name and value.
    variables: Vec<(&'static str, String)>,
    /// The outcome the log names.
    outcome: &'static str,
    /// What is wrong, as the human is told it when the lead was sent back in vain: a sentence.
    told: String,
    /// What the lead ended without, each time, for the human: the end of "ended again without".
    undone: &'static str,
}

/// A pull request that was opened or updated.
pub(super) struct Published {
    /// The pull request.
    pub(super) pr: PullRequest,
    /// The commit the gate passed on, which was pushed.
    pub(super) gated: CommitId,
    /// The commit GitHub says the pull request carries.
    pub(super) carried: CommitId,
    /// The items that go in it, in the order of the list.
    pub(super) items: Vec<ItemId>,
}

/// Tries to re-graft the commits of `tip` on top of `published` after the lead rewrote that pushed commit (a new hash
/// with the same tree and the same parents) and made more commits on top. Returns the new tip when the rewritten commit
/// was found and the later commits were recreated; `None` when the tip's first-parent line holds no such commit.
///
/// Only the commits after the pushed commit's first parent are read: on the tip's first-parent line, the one commit
/// whose first parent that is must be the rewrite. A commit with the same tree on another base (a rebase onto other
/// work) is not the lead's rewrite, and is not re-grafted away.
///
/// # Errors
/// [`PublishError::Git`] when git cannot read the commits or write the recreated ones.
async fn try_regraft(git: &Git, published: &CommitId, tip: &CommitId) -> Result<Option<CommitId>, PublishError> {
    let pushed = git.read_commit_metadata(published).await?;
    let line = git.first_parent_line_after(tip, pushed.parents.first()).await?;
    let Some((rewritten, later)) = line.split_first() else {
        return Ok(None);
    };
    let rewrite = git.read_commit_metadata(rewritten).await?;
    if rewrite.parents != pushed.parents || rewrite.tree != pushed.tree {
        return Ok(None);
    }
    let mut new_tip = published.clone();
    for commit in later {
        let meta = git.read_commit_metadata(commit).await?;
        new_tip = git.commit_tree_with_metadata(&meta.tree, &new_tip, &meta).await?;
    }
    Ok(Some(new_tip))
}

/// Re-grafts the later commits of `branch` onto the commit the harness pushed to it, when the lead rewrote that pushed
/// commit and made commits on top of it. Returns the new tip, which the branch is moved to from `tip`; nothing is pushed
/// here. A worktree with uncommitted changes is left as it is (`None`), for the gate to send back.
///
/// # Errors
/// [`PublishError`] when git cannot read the pushed commit, the worktree or the commits, or cannot move the branch:
/// also when the branch is no longer at `tip`.
async fn regraft_rewritten(git: &Git, branch: &BranchName, tip: &CommitId) -> Result<Option<CommitId>, PublishError> {
    let Some(published) = pushed_by_harness(git, branch).await? else {
        return Ok(None);
    };
    if git
        .is_ancestor(&Revision::Commit(published.clone()), &Revision::Commit(tip.clone()))
        .await?
    {
        return Ok(None);
    }
    // A dirty worktree is the gate's to send back (`GateHold::DirtyTree`): the re-graft waits until it is clean.
    match git.tree_state().await? {
        TreeState::Clean => {}
        TreeState::Dirty(_) => return Ok(None),
    }
    let Some(new_tip) = try_regraft(git, &published, tip).await? else {
        return Ok(None);
    };
    git.branch_move_from_if_tree_clean(branch, tip, &new_tip).await?;
    Ok(Some(new_tip))
}

/// The commit the harness itself last pushed to `branch`, or `None` when the harness has pushed nothing to it.
///
/// # Errors
/// [`PublishError`] when the harness's record of the pushed commit cannot be read.
async fn pushed_by_harness(git: &Git, branch: &BranchName) -> Result<Option<CommitId>, PublishError> {
    match git.rev_parse(&Revision::Published(branch.clone())).await {
        Ok(pushed) => Ok(Some(pushed)),
        Err(GitError::UnknownRevision { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Makes `origin` carry `ready.tip` on the branch decided by [`agent_core::decide::publish::publish_decision`]: pushes it, unless `origin` has it
/// there already (`carried`, what GitHub says the branch is at).
async fn carry(
    ready: &Ready,
    round: agent_core::decide::publish::RoundPublication,
    branches: &agent_core::decide::publish::PublicationBranches<'_>,
    carried: Option<&CommitId>,
) -> Result<BranchName, PublishError> {
    let remote_state = match carried {
        Some(head) if head == &ready.tip => agent_core::decide::publish::RemoteState::Equal,
        Some(head) => {
            if ready
                .git
                .is_ancestor(&Revision::Commit(head.clone()), &Revision::Commit(ready.tip.clone()))
                .await?
            {
                agent_core::decide::publish::RemoteState::Behind
            } else {
                agent_core::decide::publish::RemoteState::Diverged
            }
        }
        None => agent_core::decide::publish::RemoteState::Behind,
    };
    // A lead that rewrote a commit the harness pushed is refused here: the later commits were not re-grafted before the
    // gate (`regraft_rewritten`), and the harness does not put them back on the pushed head by itself.
    if let (agent_core::decide::publish::RemoteState::Diverged, Some(published)) = (remote_state, carried) {
        let target = agent_core::decide::publish::publish_decision(round, branches, remote_state).branch;
        if pushed_by_harness(&ready.git, target).await?.as_ref() == Some(published) {
            return Err(PublishError::RewrittenBranchRefused { branch: target.clone() });
        }
    }
    let decided = agent_core::decide::publish::publish_decision(round, branches, remote_state);
    match decided.action {
        agent_core::decide::publish::PublishAction::UpToDate => {
            ready.git.adopt_pushed(decided.branch, &ready.tip).await?;
        }
        agent_core::decide::publish::PublishAction::Push => {
            ready.git.push_commit(decided.branch, &ready.tip).await?;
        }
        agent_core::decide::publish::PublishAction::Refused => {
            return Err(PublishError::Refused {
                branch: decided.branch.clone(),
            });
        }
    }
    ready.git.branch_point_if_unheld(decided.branch, &ready.tip).await?;
    Ok(decided.branch.clone())
}

/// The item IDs `publication` is for.
fn item_ids_of(publication: &Publication) -> Vec<ItemId> {
    match &publication.publish {
        Publish::Open { items } => items.iter().map(|j| j.item).collect(),
        Publish::Update { fixing, joining, .. } => {
            fixing.iter().copied().chain(joining.iter().map(|j| j.item)).collect()
        }
    }
}

/// The numbers of the items `publication` is for.
pub(super) fn items_of(publication: &Publication) -> Vec<String> {
    match &publication.publish {
        Publish::Open { items } => items.iter().map(|joining| joining.item.to_string()).collect(),
        Publish::Update { fixing, joining, .. } => fixing
            .iter()
            .copied()
            .chain(joining.iter().map(|joining| joining.item))
            .map(|id| id.to_string())
            .collect(),
    }
}

/// The items whose branch is contained in `tip` as the same or equivalent commits.
pub(super) async fn contained(git: &Git, items: &[Joining], tip: &CommitId) -> Result<Vec<ItemId>, PublishError> {
    let mut found = Vec::new();
    for joining in items {
        let part = git
            .is_ancestor(
                &Revision::Branch(joining.branch.clone()),
                &Revision::Commit(tip.clone()),
            )
            .await?;
        if part
            || git
                .cherry(
                    &Revision::Commit(tip.clone()),
                    &Revision::Branch(joining.branch.clone()),
                )
                .await?
                .carried()
        {
            found.push(joining.item);
        }
    }
    Ok(found)
}

/// Decides and carries the publication branch for an open pull request.
async fn carry_open_pull(
    ready: &Ready,
    head_branch: &BranchName,
    ids: &[ItemId],
    team: Option<&agent_core::state::Team>,
    existing: Option<&RemotePullRequest>,
) -> Result<BranchName, PublishError> {
    let pr_branch = existing.as_ref().map(|found| &found.head_branch);
    let part_branch = if ids.iter().any(|id| team.is_some_and(|team| wants_part_head(team, *id))) {
        Some(head_branch)
    } else {
        None
    };
    let branches = agent_core::decide::publish::PublicationBranches {
        task: head_branch,
        part: part_branch,
        pr: pr_branch,
    };
    let round_pub = if part_branch.is_some() {
        agent_core::decide::publish::RoundPublication::Part
    } else {
        agent_core::decide::publish::RoundPublication::Item
    };
    carry(ready, round_pub, &branches, existing.map(|found| &found.head)).await
}

/// Why a publication failure question cannot be prepared or written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PublishQuestionError {
    /// Preparing prompt variables failed.
    #[error("cannot prepare publication variables for task {task}")]
    Variables {
        /// The task.
        task: TaskId,
        /// What failed.
        #[source]
        source: agent_core::prompt::VariablesError,
    },
    /// Rendering the question prompt failed.
    #[error("cannot render publication question for task {task}")]
    Render {
        /// The task.
        task: TaskId,
        /// What failed.
        #[source]
        source: agent_runtime::autopilot_prompts::RenderAutopilotTextError,
    },
    /// Writing the question file failed.
    #[error("cannot write publication question file {path:?} for task {task}")]
    Write {
        /// The task.
        task: TaskId,
        /// The file path.
        path: std::path::PathBuf,
        /// What failed.
        #[source]
        source: agent_runtime::text_file::ReplaceError,
    },
    /// Reading the question file back failed.
    #[error("cannot read publication question file {path:?} for task {task}")]
    Read {
        /// The task.
        task: TaskId,
        /// The file path.
        path: std::path::PathBuf,
        /// What failed.
        #[source]
        source: crate::daemon::questions::QuestionsProblem,
    },
    /// The question could not be recorded in state.
    #[error("cannot record publication question for task {task}")]
    State {
        /// The task.
        task: TaskId,
        /// What failed.
        #[source]
        source: agent_core::state::QuestionError,
    },
    /// The next question number could not be determined for the task.
    #[error("no next question number for task {task}")]
    Number {
        /// The task.
        task: TaskId,
    },
    /// Reading the daemon clock failed while keeping the asked marker.
    #[error("cannot read clock for publication question of task {task}")]
    Clock {
        /// The task.
        task: TaskId,
        /// What failed.
        #[source]
        source: agent_core::state::InvalidTimestamp,
    },
}

/// Publications folded into another, or dropped for an open pull request, because their branches point at one commit.
#[derive(Debug, PartialEq, Eq)]
struct TipFold {
    /// The commit the branches point at.
    tip: CommitId,
    /// The items of the publications folded or dropped, in plan order.
    items: Vec<ItemId>,
    /// The branch whose pull request has these items now.
    into: BranchName,
}

/// The tip of `branch` in `git`; `None` when the branch is missing or cannot be read, which is logged.
async fn readable_tip(git: &Git, team: &TeamId, branch: &BranchName) -> Option<CommitId> {
    match git.branch_tip(branch).await {
        Ok(tip) => tip,
        Err(error) => {
            // A branch that cannot be read is published as if it shared its tip with no other.
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                team = %team,
                branch = %branch,
                error = %error_chain(&error),
                "cannot read the tip of a branch: it is not folded with others"
            );
            None
        }
    }
}

/// Folds the publications of `plan` that point at one commit; `tips` has, for each publication in plan order, the tip
/// of its branch when it opens a pull request and the tip could be read.
///
/// Of a group with the same tip, the publication on `team_branch` is kept, else the first planned; the items of the
/// others join it in plan order, without duplicates. A group whose tip is the head of a branch of `reviewed` (the
/// branches of the team's open pull requests, with their tips) is dropped whole: its work is in that pull request.
fn fold_by_tip(
    plan: Vec<Publication>,
    tips: &[Option<CommitId>],
    team_branch: Option<&BranchName>,
    reviewed: &[(CommitId, BranchName)],
) -> (Vec<Publication>, Vec<TipFold>) {
    let mut groups: Vec<(&CommitId, Vec<usize>)> = Vec::new();
    for (index, tip) in tips.iter().enumerate() {
        let Some(tip) = tip else {
            continue;
        };
        match groups.iter_mut().find(|(seen, _)| *seen == tip) {
            Some((_, members)) => members.push(index),
            None => groups.push((tip, vec![index])),
        }
    }
    let mut slots: Vec<Option<Publication>> = plan.into_iter().map(Some).collect();
    let mut folds = Vec::new();
    for (tip, members) in groups {
        let (keep, into) = if let Some((_, branch)) = reviewed.iter().find(|(head, _)| head == tip) {
            (None, branch.clone())
        } else {
            let on_team_branch = |index: &usize| {
                slots
                    .get(*index)
                    .and_then(Option::as_ref)
                    .is_some_and(|publication| Some(&publication.head_branch) == team_branch)
            };
            let keep = members
                .iter()
                .copied()
                .find(on_team_branch)
                .or(members.first().copied());
            let Some((keep, into)) = keep.and_then(|keep| {
                let kept = slots.get(keep).and_then(Option::as_ref)?;
                Some((keep, kept.head_branch.clone()))
            }) else {
                continue;
            };
            (Some(keep), into)
        };
        let mut items = Vec::new();
        let mut joining = Vec::new();
        for &index in members.iter().filter(|&&index| Some(index) != keep) {
            let Some(slot) = slots.get_mut(index) else {
                continue;
            };
            let Some(Publication {
                publish: Publish::Open { items: open },
                ..
            }) = slot
            else {
                continue;
            };
            let open = std::mem::take(open);
            *slot = None;
            items.extend(open.iter().map(|join| join.item));
            joining.extend(open);
        }
        if let Some(Some(Publication {
            publish: Publish::Open { items: kept },
            ..
        })) = keep.and_then(|keep| slots.get_mut(keep))
        {
            for join in joining {
                if !kept.iter().any(|known| known.item == join.item) {
                    kept.push(join);
                }
            }
        }
        if !items.is_empty() {
            folds.push(TipFold {
                tip: tip.clone(),
                items,
                into,
            });
        }
    }
    (slots.into_iter().flatten().collect(), folds)
}

/// Formats the foreign commits and non-base merges as one line per commit for `AutopilotPrompt::ForeignCommits`:
/// short commit ID, subject, and where it came from.
fn format_foreign_commits(foreign: &Foreign) -> String {
    fn short(id: &CommitId) -> &str {
        id.as_str().get(..12).unwrap_or(id.as_str())
    }
    let mut lines = Vec::with_capacity(foreign.from_items.len().saturating_add(foreign.merges.len()));
    for entry in &foreign.from_items {
        lines.push(format!(
            "- {} {} (from branch `{}`)",
            short(&entry.commit),
            entry.subject,
            entry.branch
        ));
    }
    for entry in &foreign.merges {
        lines.push(format!(
            "- {} {} (merge of non-base parent {})",
            short(&entry.commit),
            entry.subject,
            short(&entry.parent)
        ));
    }
    lines.join("\n")
}

/// The branch of the item in `phase`, when it has one.
fn phase_branch(phase: &ItemPhase) -> Option<&BranchName> {
    match phase {
        ItemPhase::Pending => None,
        ItemPhase::InProgress { branch, .. } | ItemPhase::Fixing { branch, .. } => Some(branch),
        ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => Some(&pr.branch),
        ItemPhase::Done { completion } => match completion {
            Completion::Listed => None,
            Completion::Merged { pr, .. } => Some(&pr.branch),
        },
    }
}

/// When the lead run that judged `ledger`'s fix response started: the run recorded as checked for the item, or the
/// lead's latest completed DONE run when no run was checked yet.
fn judged_run_started(team: &Team, lead_task: &TaskId, ledger: &Findings) -> Option<Timestamp> {
    match ledger.disputes().and_then(|disputes| disputes.checked_run.as_ref()) {
        Some(run_id) => team
            .find(lead_task)
            .and_then(|(_, member)| member.runs().iter().find(|run| run.id() == run_id))
            .map(agent_core::state::Run::started_at),
        None => super::responses::response_run(team, lead_task).map(agent_core::state::Run::started_at),
    }
}

/// The unchanged-tip decision before the description files are read.
enum Unchanged {
    /// Every blocking finding has a pending explanation and no FIXED answer claims a commit.
    Accounted,
    /// Every item has a FIXED answer for its open blockers and a description file to compare with its judged run.
    Described(Vec<DescriptionCheck>),
    /// The pass is sent back with the no-commit reason.
    Missing,
}

/// One item's description file and the start of the lead run judged as its fix response.
struct DescriptionCheck {
    /// Item whose description file decides verification.
    item: ItemId,
    /// Path of the item's description file in the lead task's directory.
    path: PathBuf,
    /// Start of the lead run judged as the response to the fix pass.
    started: Timestamp,
}

/// Whether a description file modified at `modified` counts as changed since `started`.
fn modified_at_or_after(modified: SystemTime, started: Timestamp) -> bool {
    modified >= SystemTime::from(started.as_utc())
}

/// Warns that the modification time of the description file `path` of `item` cannot be read.
fn warn_description_mtime(team: &TeamId, item: ItemId, path: &Path, error: &std::io::Error) {
    tracing::warn!(
        event = LogEvent::RoundChanged.as_str(),
        team = %team,
        item = %item,
        path = %path.display(),
        error = %error,
        change = "description_mtime_unreadable",
        "the modification time of the item's description cannot be read: it does not count as changed"
    );
}

/// Whether every blocking finding of `fixing` has a pending explanation and no FIXED answer claims a commit.
fn unchanged_accounted(team: &Team, fixing: &[ItemId]) -> bool {
    fixing.iter().all(|id| {
        team.item(*id).is_some_and(|item| {
            item.findings().is_some_and(|ledger| {
                NonZeroU32::new(crate::daemon::merge::pull_passes(team, item))
                    .is_none_or(|pass| ledger.fixed_answers(pass).is_empty())
                    && ledger
                        .entries()
                        .iter()
                        .filter(|entry| {
                            entry.status == agent_core::state::FindingStatus::Open && entry.finding.severity.blocks()
                        })
                        .all(|entry| {
                            ledger.disputes().is_some_and(|disputes| {
                                disputes.explanations.get(&entry.number).is_some_and(|explanation| {
                                    explanation.status == agent_core::state::ExplanationStatus::Pending
                                })
                            })
                        })
            })
        })
    })
}

/// The most recently merged record of `team`, whether on a completed item or a durable split round.
fn newest_merged_record(team: &Team) -> Option<(PullRequest, Option<MergeReceipt>)> {
    let items = team.items().iter().filter_map(|item| match item.phase() {
        ItemPhase::Done {
            completion: Completion::Merged { pr, at, .. },
        } => Some((*at, pr.clone(), item.phase().merge_receipt())),
        ItemPhase::Pending
        | ItemPhase::InProgress { .. }
        | ItemPhase::InReview { .. }
        | ItemPhase::Fixing { .. }
        | ItemPhase::Approved { .. }
        | ItemPhase::Done {
            completion: Completion::Listed,
        } => None,
    });
    let rounds = team.rounds().iter().filter_map(|round| {
        let receipt = round.merge_receipt()?.clone();
        let at = match round.life() {
            RoundLife::Closed { at, .. } => *at,
            RoundLife::Open => round.opened_at(),
        };
        Some((at, receipt.pr.clone(), Some(receipt)))
    });
    items
        .chain(rounds)
        .max_by_key(|(at, ..)| *at)
        .map(|(_, pr, receipt)| (pr, receipt))
}

impl Owner {
    /// The tip of `branch`, the branch of an item in the worktree of `lead`, and whether the worktree has it out.
    ///
    /// The tip is the tip of `branch` when the worktree has the work of another item of the team out — its branch, or a
    /// detached `HEAD` at that branch's tip: what is committed there is not the work of this item. Otherwise the work is what
    /// the worktree has out — also a detached `HEAD` or a branch of the lead's own that goes on from the item — and its `HEAD`
    /// is the tip.
    ///
    /// # Errors
    /// [`PublishError`] when the worktree's git cannot be opened or cannot name a commit, or when another item is out and
    /// neither `branch` nor its last known tip on `origin` exists.
    pub(super) async fn item_tip(&self, lead: &Lead, branch: &BranchName) -> Result<ItemTip, PublishError> {
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let head = git.rev_parse(&Revision::Head).await?;
        let tip = git.branch_tip(branch).await?;
        if tip.as_ref() == Some(&head) {
            return Ok(ItemTip {
                tip: head,
                checked_out: true,
            });
        }
        if !self.another_item_is_out(&git, lead, branch, &head).await? {
            // The work that the worktree has out is the item's: the item's branch is out, or the branch is no item's — a part's,
            // a returned delivery's or the lead's own — and is made of what the worktree has out.
            return Ok(ItemTip {
                tip: head,
                checked_out: true,
            });
        }
        // Another item's work is out: what is committed there is not this item's, so the item's own tip is the one to judge
        // and push. Without a local branch that is the last tip known on `origin`; when that is unknown too, there is no tip
        // to name, and the error says so instead of publishing what the worktree has out.
        let tip = match tip {
            Some(tip) => tip,
            None => git.rev_parse(&Revision::RemoteBranch(branch.clone())).await?,
        };
        Ok(ItemTip {
            tip,
            checked_out: false,
        })
    }

    /// Whether the worktree of `lead`, which has `head` out, has the work of an item of its team other than the one on
    /// `branch`: the branch of such an item is out, or `HEAD` is detached at the tip of one.
    async fn another_item_is_out(
        &self,
        git: &Git,
        lead: &Lead,
        branch: &BranchName,
        head: &CommitId,
    ) -> Result<bool, PublishError> {
        let items = self.item_branches(lead);
        // A branch that is no item's — a part's, a returned delivery's, or the lead's own, which integrates the work of the
        // items — is made of what the worktree has out, whichever item that is.
        if !items.contains(branch) {
            return Ok(false);
        }
        if let Some(out) = git.current_branch().await? {
            return Ok(out != *branch && items.contains(&out));
        }
        for other in items.into_iter().filter(|other| other != branch) {
            if git.branch_tip(&other).await?.as_ref() == Some(head) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The branches of the items of the team of `lead`, in any phase.
    fn item_branches(&self, lead: &Lead) -> Vec<BranchName> {
        self.parts.state.find_task(&lead.task).map_or_else(Vec::new, |found| {
            found
                .team
                .items()
                .iter()
                .filter_map(|item| phase_branch(item.phase()).cloned())
                .collect()
        })
    }

    /// Publishes the branches of `team_id` that are ready: its pull requests are opened or updated, and its items go in
    /// review.
    #[expect(clippy::too_many_lines, reason = "the publication steps run in order")]
    pub(super) async fn publish_branches(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        let plan = plan_publications(team).map_err(|source| OwnerError::Publications {
            team: team_id.clone(),
            source,
        })?;
        if plan.is_empty() {
            return Ok(());
        }
        let lead = self.lead_of(team_id)?;
        let plan = self.fold_same_tip(team_id, &lead, plan).await?;
        for publication in plan {
            if let Publish::Update { fixing, .. } = &publication.publish
                && self.held_for_response(team_id, fixing)
            {
                continue;
            }

            let now = Timestamp::now(&self.parts.clock)?;
            let key = (team_id.clone(), publication.head_branch.clone());
            if self.watch.retry_at.get(&key).is_some_and(|retry| *retry > now) {
                continue;
            }
            let lead = self.publisher_of(team_id, &publication.publisher)?;
            let site = Site {
                pulls,
                team: team_id,
                lead: &lead,
            };
            if self.recover_publish_question(site, &publication, now).await? {
                continue;
            }
            let items = items_of(&publication);
            let rounds = self.publication_rounds(team_id, &items);
            for round in &rounds {
                self.watch.waits.remove(round);
            }
            let attempt = self.try_publish(site, &publication, now).await;
            self.remember_publication_wait(&rounds, &attempt);
            match attempt {
                Ok(Attempt::Nothing) => {}
                Ok(Attempt::InBase { items }) => self.deliver_in_base(team_id, &items, now, look).await?,
                Ok(Attempt::WaitsForMember { items }) => self.note_member_wait(team_id, &lead.task, &items),
                Ok(Attempt::Published(published)) => {
                    self.watch.retry_at.remove(&key);
                    self.parts.state.escalations_mut().clear_gate(&lead.task);
                    self.watch.own_gates.remove(&lead.task);
                    self.each_item(team_id, &published.items, |item| {
                        item.reset_publish_tries();
                        item.clear_publish_question();
                        Ok(())
                    })?;
                    self.save().await?;
                    if self.record_publication(team_id, &publication, &published, look)? {
                        self.note_reviewed(&lead, &published.pr.branch, &published.gated).await;
                    }
                    self.clear_produced_sent_back(&lead.task).await;
                    self.start_stage(
                        team_id,
                        &lead,
                        published.pr.number,
                        StageName::AfterPrPublished,
                        Some(&published.gated),
                    )
                    .await;
                }
                Ok(Attempt::Held(super::checks::Held::ProducedList { tip, text })) => {
                    self.watch.retry_at.remove(&key);
                    self.send_back_produced_list(site, tip, text, look).await?;
                }
                Ok(Attempt::Held(super::checks::Held::ProducedListRepeat { tip, reason })) => {
                    self.watch.retry_at.remove(&key);
                    self.notify_produced_list_held(site, &publication, &tip, &reason, now);
                }
                Ok(Attempt::Held(held)) => {
                    self.watch.retry_at.remove(&key);
                    self.hold_round(pulls, team_id, &lead, &held, look)?;
                }
                Ok(Attempt::SentBack { tip, hold }) => {
                    self.send_back_for_gate(site, &publication, (&tip, &hold), now, look)
                        .await?;
                }
                Ok(Attempt::Uncommitted { tip, reason }) => {
                    self.send_back_uncommitted(site, &publication, (&tip, reason), now, look)
                        .await?;
                }
                Ok(Attempt::OffBranch {
                    tip,
                    branch,
                    checked_out,
                }) => {
                    self.send_back_to_branch(site, &publication, (&tip, &branch, &checked_out), now, look)
                        .await?;
                }
                Ok(Attempt::NotJoined { tip, missing }) => {
                    self.send_back_to_join(site, &publication, (&tip, &missing), now, look)
                        .await?;
                }
                Ok(Attempt::ForeignCommits {
                    tip,
                    base,
                    items,
                    foreign,
                }) => {
                    self.send_back_foreign_commits(site, &publication, (&tip, &base, &items, &foreign), now, look)
                        .await?;
                }
                Err(error) => self.publish_failed(site, &publication, &error, now, look).await?,
            }
        }
        Ok(())
    }

    /// Folds the [`Publish::Open`] publications of `team_id` whose branches point at the same commit into one pull
    /// request, and drops those whose commit is the head of an open pull request of the team: two pull requests of one
    /// commit would review the same work twice. A branch whose tip cannot be read is published as planned.
    ///
    /// A team in the per-item mode is not folded: each of its items is published on its own.
    ///
    /// Each fold or drop is logged once per (team, tip); the pairs of the team whose tip no open publication points at
    /// any more are forgotten, so that a tip that moves away and comes back is logged again.
    async fn fold_same_tip(
        &mut self,
        team_id: &TeamId,
        lead: &Lead,
        plan: Vec<Publication>,
    ) -> Result<Vec<Publication>, OwnerError> {
        if !plan
            .iter()
            .any(|publication| matches!(publication.publish, Publish::Open { .. }))
        {
            // No branch of the team points at a logged tip any more.
            self.logged_tip_folds.retain(|(team, _)| team != team_id);
            return Ok(plan);
        }
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(plan);
        };
        if team.publication() == PublicationMode::PerItem {
            // Every item has a pull request of its own, whatever the tips of the branches: none joins another's.
            return Ok(plan);
        }
        let team_branch = team_branch(team).map_err(|source| OwnerError::Publications {
            team: team_id.clone(),
            source,
        })?;
        let mut review_branches: Vec<BranchName> = Vec::new();
        for item in team.items() {
            if let ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } | ItemPhase::Fixing { pr, .. } =
                item.phase()
                && !review_branches.contains(&pr.branch)
            {
                review_branches.push(pr.branch.clone());
            }
        }
        let git = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => git,
            Err(error) => {
                // The publications go on as planned: publishing them meets the same worktree and reports it.
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team_id,
                    error = %error_chain(&error),
                    "cannot open the lead's worktree: branches with the same tip are not folded"
                );
                return Ok(plan);
            }
        };
        let mut tips = Vec::with_capacity(plan.len());
        for publication in &plan {
            tips.push(match publication.publish {
                Publish::Open { .. } => readable_tip(&git, team_id, &publication.head_branch).await,
                Publish::Update { .. } => None,
            });
        }
        let mut reviewed = Vec::with_capacity(review_branches.len());
        for branch in review_branches {
            if let Some(tip) = readable_tip(&git, team_id, &branch).await {
                reviewed.push((tip, branch));
            }
        }
        self.logged_tip_folds
            .retain(|(team, tip)| team != team_id || tips.contains(&Some(tip.clone())));
        let (plan, folds) = fold_by_tip(plan, &tips, team_branch.as_ref(), &reviewed);
        for fold in folds {
            if self.logged_tip_folds.insert((team_id.clone(), fold.tip)) {
                let items = fold
                    .items
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                log_decision(
                    "publish",
                    &format!("team={team_id}, items={items}, into={}", fold.into),
                    "same tip as another branch",
                );
            }
        }
        Ok(plan)
    }

    /// Closes carried member work through the existing merged-delivery lifecycle.
    async fn deliver_in_base(
        &mut self,
        team_id: &TeamId,
        items: &[ItemId],
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        // The classifier puts an item in the base only when the team has a merged PR, so this is not expected.
        let Some((pr, receipt)) = newest_merged_record(team) else {
            tracing::warn!(event = LogEvent::RoundChanged.as_str(), change = "delivered_in_base_refused",
                team = %team_id, items = ?items, reason = "the team has no merged pull request",
                "member work already carried by the base was not delivered");
            return Ok(());
        };
        for item in items {
            let mut team = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let round = team
                .round_of(*item)
                .map(|round| round.id().clone())
                .ok_or_else(|| OwnerError::LostItem {
                    team: team_id.clone(),
                    item: *item,
                })?;
            if let Err(refused) = team.deliver_round_with_pr(&round, pr.clone()) {
                // The state refused the close and changed nothing: the item stays with the ordinary lists, and one
                // team's round must not end the daemon for every team.
                tracing::warn!(event = LogEvent::RoundChanged.as_str(), change = "delivered_in_base_refused",
                    team = %team_id, %round, %item, pr = pr.number.get().get(),
                    error = %error_chain(&refused),
                    "member work already carried by the base was not delivered");
                continue;
            }
            self.finish_delivery(team_id, &round, now, look, receipt.as_ref())?;
            self.save().await?;
            tracing::info!(event = LogEvent::RoundChanged.as_str(), change = "delivered_in_base",
                team = %team_id, %round, %item, pr = pr.number.get().get(),
                "member work already carried by the base was delivered");
        }
        Ok(())
    }

    /// Lets the lead, which is sent back because its answer FIXED has no commit, answer the fix pass of `fixing` again: the
    /// answer of that pass is read once more, so that the lead can explain the finding instead of committing a fix.
    fn reopen_fix_answers(&mut self, team_id: &TeamId, fixing: &[ItemId]) {
        let Some(mut team) = self.parts.state.team_mut(team_id) else {
            return;
        };
        for id in fixing {
            if let Some(mut progress) = team.item_mut(*id)
                && let Some(disputes) = progress
                    .findings_mut()
                    .and_then(agent_core::state::Findings::disputes_mut)
            {
                disputes.answered_pass = 0;
            }
        }
    }

    /// Finds the rounds whose items this publication carries.
    fn publication_rounds(&self, team: &TeamId, items: &[String]) -> Vec<agent_core::ids::RoundId> {
        self.parts
            .state
            .team(team)
            .into_iter()
            .flat_map(agent_core::state::Team::rounds)
            .filter(|round| round.item().is_some_and(|id| items.contains(&id.to_string())))
            .map(|round| round.id().clone())
            .collect()
    }

    /// Finds the rounds whose items this publication carries and that are still open: a round of an item that closed
    /// before (the merged part of a split item) has no step left to take a checkpoint of.
    pub(super) fn open_publication_rounds(&self, team: &TeamId, items: &[String]) -> Vec<agent_core::ids::RoundId> {
        self.parts
            .state
            .team(team)
            .into_iter()
            .flat_map(agent_core::state::Team::open_rounds)
            .filter(|round| round.item().is_some_and(|id| items.contains(&id.to_string())))
            .map(|round| round.id().clone())
            .collect()
    }

    /// Retains the pending operation when publication leaves an idle round open.
    fn remember_publication_wait(
        &mut self,
        rounds: &[agent_core::ids::RoundId],
        attempt: &Result<Attempt, PublishError>,
    ) {
        let obligation = match attempt {
            Ok(Attempt::Nothing | Attempt::Published(_) | Attempt::WaitsForMember { .. } | Attempt::InBase { .. }) => {
                None
            }
            Ok(Attempt::Held(
                super::checks::Held::Waiting
                | super::checks::Held::Notify
                | super::checks::Held::ProducedListRepeat { .. },
            )) => Some(Obligation::Human),
            // The census lists the tests in the gate service's slot: the harness owes it (#1069).
            Ok(Attempt::Held(super::checks::Held::Census)) => Some(Obligation::Gate),
            Ok(Attempt::Held(super::checks::Held::Checklist)) | Err(_) => Some(Obligation::Review),
            Ok(
                Attempt::Held(super::checks::Held::WakeLead | super::checks::Held::ProducedList { .. })
                | Attempt::SentBack { .. }
                | Attempt::OffBranch { .. }
                | Attempt::Uncommitted { .. }
                | Attempt::NotJoined { .. }
                | Attempt::ForeignCommits { .. },
            ) => Some(Obligation::LeadCorrection),
        };
        if let Some(obligation) = obligation {
            for round in rounds {
                self.watch.waits.insert(round.clone(), obligation);
            }
        }
    }

    /// Records each unfinished member delivery once until the lead starts another run.
    fn note_member_wait(&mut self, team_id: &TeamId, lead: &TaskId, items: &[ItemId]) {
        let Some(team) = self.parts.state.team(team_id) else {
            return;
        };
        let items: HashSet<_> = items.iter().copied().collect();
        for progress in team.items().iter().filter(|progress| items.contains(&progress.id())) {
            if let ItemPhase::InProgress { assignee, .. } = progress.phase()
                && let Some(member) = self.task_of(team_id, assignee)
                && self.waits_told.insert((lead.clone(), progress.id()))
            {
                tracing::info!(event = LogEvent::ChecksDecided.as_str(), outcome = "waits_for_member",
                    team = %team_id, task = %lead, item = %progress.id(), %member,
                    "the lead waits for the member to deliver its item");
            }
        }
    }

    /// Separates unfinished member deliveries from finished member branches and the lead's responsibilities.
    async fn classify_no_commit(
        &self,
        team: &Team,
        lead: &Lead,
        items: &[Joining],
        comparison: (&Git, &Revision),
    ) -> Result<NoCommitSplit, PublishError> {
        let mut split = NoCommitSplit::default();
        let has_merged_pr =
            team.newest_merged_pr().is_some() || team.rounds().iter().any(|round| round.merge_receipt().is_some());
        for joining in items {
            let progress = team.item(joining.item);
            let holder = progress
                .and_then(|item| match item.phase() {
                    ItemPhase::InProgress { assignee, .. } => self.task_of(team.id(), assignee),
                    ItemPhase::Pending
                    | ItemPhase::InReview { .. }
                    | ItemPhase::Fixing { .. }
                    | ItemPhase::Approved { .. }
                    | ItemPhase::Done { .. } => None,
                })
                .and_then(|task| team.find(&task))
                .map(|(_, member)| member);
            let done = match (holder, progress) {
                (Some(member), Some(item)) => holder_reported_done(team, item, member),
                (Some(_), None) | (None, _) => false,
            };
            // Only a round that still works on the item can be delivered: one a stop of the team abandoned stays as it is.
            let working = team
                .round_of(joining.item)
                .is_some_and(agent_core::state::Round::is_open);
            if done && holder.is_some_and(|member| member.task() != &lead.task) && has_merged_pr && working {
                let (git, base) = comparison;
                let branch = Revision::Branch(joining.branch.clone());
                let carried = if git.cherry(base, &branch).await?.carried() {
                    true
                } else {
                    let tip = git.rev_parse(&branch).await?;
                    git.is_merged(&Revision::Commit(tip.clone()), base, team).await?
                        && !git.on_first_parent_line(base, &tip).await?
                };
                if carried {
                    split.in_base.push(joining.clone());
                    continue;
                }
            }
            let destination = match holder {
                Some(member) if member.task() != &lead.task && member.status() == TaskStatus::Waiting => {
                    if done {
                        &mut split.unjoined
                    } else {
                        &mut split.undelivered
                    }
                }
                Some(_) | None => &mut split.own,
            };
            destination.push(joining.clone());
        }
        Ok(split)
    }

    /// Reads the authoritative base only when publication needs the finished lead's ancestry.
    async fn publication_ancestry(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        git: &Git,
        tip: &CommitId,
    ) -> Result<(Option<Revision>, bool), PublishError> {
        let lead = site.lead;
        if lead.done {
            let ids = item_ids_of(publication);
            let conflict = self.pull_request_of_items(site.team, &ids).filter(|pr| {
                self.in_merge_conflict(site.team, &ids)
                    || self.watch.conflict_bases.contains_key(&(site.team.clone(), pr.number))
            });
            let commit = if let Some(pr) = conflict {
                self.conflict_base_tip((site.team.clone(), pr.number), &lead.repo, git)
                    .await?
            } else {
                let base = self.base_branch(&lead.repo)?;
                self.base_tip(&lead.repo, git, &base).await?
            };
            let base = Revision::Commit(commit);
            let team = self.parts.state.team(site.team).ok_or_else(|| OwnerError::LostTeam {
                team: site.team.clone(),
            })?;
            let own_work = !git.is_merged(&Revision::Commit(tip.clone()), &base, team).await?;
            Ok((Some(base), own_work))
        } else {
            // The waiting decision uses ancestry only after the lead finishes.
            Ok((None, false))
        }
    }

    /// Pushes the branch of `publication` and opens or updates its pull request when the lead's gate passed at its tip and
    /// the checks before the review let the round go to it.
    pub(super) async fn try_publish(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        now: Timestamp,
    ) -> Result<Attempt, PublishError> {
        let lead = site.lead;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let ItemTip { tip, checked_out } = self.item_tip(lead, &publication.head_branch).await?;
        // A lead that is done and rewrote a commit the harness pushed gets its later commits re-grafted onto it. The tip
        // is new, so the gate runs on it: this pass ends here, and the next one publishes the re-grafted tip.
        if checked_out && lead.done && regraft_rewritten(&git, &publication.head_branch, &tip).await?.is_some() {
            return Ok(Attempt::Nothing);
        }
        // A gate of the harness that still runs decides nothing yet; the record is read after it, so that it is not older.
        let own = self.own_gate_state(&lead.task, &tip);
        if own == Own::Running {
            return Ok(Attempt::Nothing);
        }
        let record = self.parts.store.load_gate_record(&lead.task).await?;
        let (base, own_work) = self.publication_ancestry(site, publication, &git, &tip).await?;
        let waiting = Waiting {
            tip: &tip,
            lead_done: lead.done,
            // A tip contained in the fetched remote base carries no work of the lead's own.
            own_work,
            record: record.as_ref(),
            harness_gate: match own {
                Own::NotRun | Own::Running => HarnessGate::NotRun,
                Own::Ran { retry: false } => HarnessGate::Ran,
                Own::Ran { retry: true } => HarnessGate::Retried,
            },
        };
        let record = match (gate_step(&waiting), record, base) {
            (GateStep::Publish, Some(record), _) => record,
            (GateStep::Publish | GateStep::Wait, _, _) => return Ok(Attempt::Nothing),
            // The gate of the harness runs in the worktree: it sees the tip of the item's branch only when the worktree has it out.
            (GateStep::Run | GateStep::Retry, _, _) if !checked_out => {
                let checked_out = super::super::item_branch::named(git.current_branch().await?.as_ref());
                return Ok(Attempt::OffBranch {
                    tip,
                    branch: publication.head_branch.clone(),
                    checked_out,
                });
            }
            (GateStep::Run, _, _) => {
                self.start_own_gate(&lead.task, &tip, false);
                return Ok(Attempt::Nothing);
            }
            (GateStep::Retry, _, _) => {
                self.start_own_gate(&lead.task, &tip, true);
                return Ok(Attempt::Nothing);
            }
            (GateStep::SendBack(GateHold::NoCommit), _, Some(base)) => {
                if let Publish::Open { items } = &publication.publish
                    && let Some(team) = self.parts.state.team(site.team)
                {
                    let mut split = self.classify_no_commit(team, lead, items, (&git, &base)).await?;
                    if !split.in_base.is_empty() {
                        return Ok(Attempt::InBase {
                            items: split.in_base.into_iter().map(|joining| joining.item).collect(),
                        });
                    }
                    let mut missing = Vec::new();
                    // The classifier has no publication head: a finished item on that head is the lead's responsibility.
                    for joining in split.unjoined {
                        if joining.branch == publication.head_branch {
                            split.own.push(joining);
                        } else {
                            missing.push(joining);
                        }
                    }
                    if split.own.is_empty() {
                        return Ok(if missing.is_empty() {
                            Attempt::WaitsForMember {
                                items: split.undelivered.into_iter().map(|joining| joining.item).collect(),
                            }
                        } else {
                            debug_assert!(
                                team.publication() != PublicationMode::PerItem,
                                "NotJoined is never chosen for a PerItem team"
                            );
                            Attempt::NotJoined { tip, missing }
                        });
                    }
                }
                return Ok(Attempt::SentBack {
                    tip,
                    hold: GateHold::NoCommit,
                });
            }
            (GateStep::SendBack(hold), _, _) => return Ok(Attempt::SentBack { tip, hold }),
        };
        let ready = Ready { git, tip, record };
        // The checkpoints of the steps so far are in the history before the branch is pushed.
        self.flush_checkpoints().await;
        match &publication.publish {
            Publish::Open { items } => {
                self.open_pull_request(site, &publication.head_branch, items, &ready, now)
                    .await
            }
            Publish::Update { pr, fixing, joining } => {
                self.update_pull_request(site, (pr, fixing), joining, &ready, now).await
            }
        }
    }

    /// Finds the open pull request or creates a draft pull request for the publication.
    async fn find_or_create_pull_request(
        &mut self,
        site: Site<'_>,
        head_branch: &BranchName,
        ids: &[ItemId],
        ready: &Ready,
        existing: Option<RemotePullRequest>,
    ) -> Result<RemotePullRequest, PublishError> {
        let Site { pulls, team, lead } = site;
        let text = self.pull_text_of(pulls, team, lead, ids, &ready.record).await?;
        let base = self.base_branch(&lead.repo)?;
        let github = self.github_for(pulls, &lead.repo, &ready.git).await?;
        if let Some(mut found) = existing {
            if found.head != ready.tip {
                found.head = ready.tip.clone();
                self.record_event(
                    team,
                    self.rounds_of_items(team, ids),
                    HistoryEvent::PullPushed {
                        pr: found.number,
                        head: ready.tip.clone(),
                    },
                );
            }
            Ok(found)
        } else {
            self.flush_checkpoints().await;
            let body = self.link_commits(&lead.repo, &ready.git, &ready.tip, &text.body).await;
            let created = github
                .create_pull_request(&NewPullRequest {
                    title: text.title,
                    body,
                    head: head_branch.clone(),
                    base,
                    readiness: Readiness::Draft,
                })
                .await?;
            self.parts.state.escalations_mut().clear_asleep_wakes(team);
            self.record_event(
                team,
                self.rounds_of_items(team, ids),
                HistoryEvent::PullOpened {
                    number: created.number,
                    branch: head_branch.clone(),
                    head: created.head.clone(),
                    title: created.title.clone(),
                    body: created.body.clone(),
                },
            );
            Ok(created)
        }
    }

    /// Finalizes description and marks draft PR ready for review.
    async fn finalize_opened_pull(
        &mut self,
        site: Site<'_>,
        ids: &[ItemId],
        ready: &Ready,
        remote: &RemotePullRequest,
    ) -> Result<(), PublishError> {
        let Site { pulls, team, lead } = site;
        let text = self.pull_text_of(pulls, team, lead, ids, &ready.record).await?;
        let body = self.disclosed(lead, ready, &text.body, None).await?;
        let body = if body == remote.body {
            body
        } else {
            refresh_harness_files(&self.origin_url_of(&lead.repo, &ready.git).await, &body, &text.body)
        };
        let body = self.link_commits(&lead.repo, &ready.git, &ready.tip, &body).await;
        let github = self.github_for(pulls, &lead.repo, &ready.git).await?;
        if body != remote.body {
            let update = PullRequestUpdate {
                body: Some(body),
                ..PullRequestUpdate::default()
            };
            github.update_pull_request(remote.number, &update).await?;
        }
        // The checkpoint of the opening is in the history before the pull request is marked ready.
        self.flush_checkpoints().await;
        github.mark_ready(remote.number).await?;
        self.record_event(
            team,
            self.rounds_of_items(team, ids),
            HistoryEvent::PullReady { pr: remote.number },
        );
        Ok(())
    }

    /// Opens the pull request of the finished `items` whose branches `ready.tip` contains: pushes the branch, finds the
    /// pull request an earlier attempt opened or opens a draft, and marks it ready.
    async fn open_pull_request(
        &mut self,
        site: Site<'_>,
        head_branch: &BranchName,
        items: &[Joining],
        ready: &Ready,
        now: Timestamp,
    ) -> Result<Attempt, PublishError> {
        let Site { pulls, team, lead } = site;
        let ids = contained(&ready.git, items, &ready.tip).await?;
        if ids.is_empty() {
            // A lead that is done handed its branch over: with none of the finished items in it nothing would ever be
            // published, and nobody would be told. A lead that is not done is still at it.
            return Ok(if lead.done && !items.is_empty() {
                debug_assert!(
                    self.parts
                        .state
                        .team(team)
                        .is_none_or(|found| found.publication() != PublicationMode::PerItem),
                    "NotJoined is never chosen for a PerItem team"
                );
                Attempt::NotJoined {
                    tip: ready.tip.clone(),
                    missing: items.to_vec(),
                }
            } else {
                Attempt::Nothing
            });
        }
        if let Some(foreign) = self
            .check_per_item_foreign(site, head_branch, &ids, (ready, None))
            .await?
        {
            return Ok(foreign);
        }
        let github = self.github_for(pulls, &lead.repo, &ready.git).await?;
        let existing = github.find_open_pull_request(head_branch).await?;
        let published_branch =
            carry_open_pull(ready, head_branch, &ids, self.parts.state.team(team), existing.as_ref()).await?;
        let head_branch = &published_branch;
        let remote = self
            .find_or_create_pull_request(site, head_branch, &ids, ready, existing)
            .await?;
        // The round goes to the reviewers only when the checks let it: until then the pull request stays a draft.
        let reviewing = Reviewing {
            items: &ids,
            ready,
            branch: head_branch,
            pr: remote.number,
            description: &remote.body,
        };
        if let Some(held) = Box::pin(self.check_before_publish(site, &reviewing, &Stage::First, now)).await? {
            return Ok(Attempt::Held(held));
        }
        self.finalize_opened_pull(site, &ids, ready, &remote).await?;
        Ok(Attempt::Published(Published {
            pr: PullRequest {
                number: remote.number,
                branch: head_branch.clone(),
                opened_at: now,
            },
            gated: ready.tip.clone(),
            carried: remote.head,
            items: ids,
        }))
    }

    /// Runs the produced-list check, the worker's checklist, and then the checks before the review; returns the first
    /// hold.
    async fn check_before_publish(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        stage: &Stage,
        now: Timestamp,
    ) -> Result<Option<super::checks::Held>, PublishError> {
        if let Some(held) = self.check_produced_lists(site, reviewing).await? {
            return Ok(Some(held));
        }
        if let Some(held) = Box::pin(self.checklist_before_review(site, reviewing, stage, now)).await? {
            return Ok(Some(held));
        }
        self.check_before_review(site, reviewing, now).await
    }

    /// Whether the update of a pull request whose items `fixing` are fixed waits: the lead's fix response to the pull
    /// request's fix pass is not taken yet, or a second opinion of that pass is still out or confirmed a blocker.
    fn held_for_response(&self, team_id: &TeamId, fixing: &[ItemId]) -> bool {
        let Some(team) = self.parts.state.team(team_id) else {
            return false;
        };
        fixing.iter().filter_map(|id| team.item(*id)).any(|item| {
            let passes = crate::daemon::merge::pull_passes(team, item);
            item.findings().is_some_and(|ledger| {
                ledger.disputes().is_some_and(|d| d.answered_pass != passes)
                    || std::num::NonZeroU32::new(passes).is_some_and(|pass| {
                        matches!(
                            agent_core::decide::opinion::after_opinions(
                                ledger,
                                pass,
                                &ledger.fixed_answers(pass),
                                agent_core::decide::opinion::Tip::Changed
                            ),
                            agent_core::decide::opinion::Next::AwaitOpinions
                                | agent_core::decide::opinion::Next::FixConfirmed(_)
                        )
                    })
            })
        })
    }

    /// Plans the unchanged-tip decision without reading the description files.
    fn unchanged_plan(&self, team: &TeamId, fixing: &[ItemId]) -> Unchanged {
        let Some(found) = self.parts.state.team(team) else {
            return Unchanged::Missing;
        };
        if unchanged_accounted(found, fixing) {
            return Unchanged::Accounted;
        }
        let Some(pr) = fixing.iter().find_map(|id| {
            found.item(*id).and_then(|item| match item.phase() {
                ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } | ItemPhase::Fixing { pr, .. } => {
                    Some(pr)
                }
                ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => None,
            })
        }) else {
            return Unchanged::Missing;
        };
        let Some(lead_task) = publisher_of_pr(found, pr) else {
            return Unchanged::Missing;
        };
        self.description_checks(found, fixing, &lead_task)
            .map_or(Unchanged::Missing, Unchanged::Described)
    }

    /// The description file checks of every item in `fixing`, when each has a FIXED answer covering its open blockers and
    /// a judged lead run.
    fn description_checks(&self, team: &Team, fixing: &[ItemId], lead_task: &TaskId) -> Option<Vec<DescriptionCheck>> {
        fixing
            .iter()
            .map(|id| {
                let item = team.item(*id)?;
                let ledger = item.findings()?;
                let pass = NonZeroU32::new(crate::daemon::merge::pull_passes(team, item))?;
                let fixed = ledger.fixed_answers(pass);
                if fixed.is_empty() {
                    return None;
                }
                let covered = ledger
                    .entries()
                    .iter()
                    .filter(|entry| {
                        entry.status == agent_core::state::FindingStatus::Open && entry.finding.severity.blocks()
                    })
                    .all(|entry| {
                        let pending = ledger.disputes().is_some_and(|disputes| {
                            disputes.explanations.get(&entry.number).is_some_and(|explanation| {
                                explanation.status == agent_core::state::ExplanationStatus::Pending
                            })
                        });
                        pending || fixed.contains(&entry.number)
                    });
                if !covered {
                    return None;
                }
                let started = judged_run_started(team, lead_task, ledger)?;
                let path = self
                    .parts
                    .store
                    .home()
                    .task_dir(lead_task)
                    .join(crate::daemon::pr::description::lead_description_file(Some(*id)));
                Some(DescriptionCheck {
                    item: *id,
                    path,
                    started,
                })
            })
            .collect()
    }

    /// Checks whether every blocking finding was answered without claiming a committed fix.
    #[cfg(test)]
    fn unchanged_answers(&self, team: &TeamId, fixing: &[ItemId]) -> Answers {
        match self.unchanged_plan(team, fixing) {
            Unchanged::Accounted => Answers::Accounted,
            Unchanged::Missing => Answers::Missing,
            Unchanged::Described(checks) => {
                let changed = checks.iter().all(|check| {
                    let modified = match std::fs::metadata(&check.path) {
                        Ok(metadata) => metadata.modified(),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
                        Err(source) => Err(source),
                    };
                    match modified {
                        Ok(modified) => modified_at_or_after(modified, check.started),
                        Err(error) => {
                            warn_description_mtime(team, check.item, &check.path, &error);
                            false
                        }
                    }
                });
                if changed { Answers::Described } else { Answers::Missing }
            }
        }
    }

    /// Checks whether every blocking finding was answered without claiming a committed fix, reading description metadata
    /// asynchronously.
    async fn unchanged_answers_async(&self, team: &TeamId, fixing: &[ItemId]) -> Answers {
        match self.unchanged_plan(team, fixing) {
            Unchanged::Accounted => Answers::Accounted,
            Unchanged::Missing => Answers::Missing,
            Unchanged::Described(checks) => {
                for check in checks {
                    let modified = match tokio::fs::metadata(&check.path).await {
                        Ok(metadata) => metadata.modified(),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Answers::Missing,
                        Err(error) => Err(error),
                    };
                    match modified {
                        Ok(modified) if modified_at_or_after(modified, check.started) => {}
                        Ok(_) => return Answers::Missing,
                        Err(error) => {
                            warn_description_mtime(team, check.item, &check.path, &error);
                            return Answers::Missing;
                        }
                    }
                }
                Answers::Described
            }
        }
    }

    /// Member branches that must be integrated before the existing pull request can be updated.
    fn member_fix_branches(&self, team: &TeamId, fixing: &[ItemId], lead: &Lead) -> Vec<Joining> {
        self.parts
            .state
            .team(team)
            .into_iter()
            .flat_map(|team| fixing.iter().filter_map(|id| team.item(*id)))
            .filter_map(|item| match item.phase() {
                ItemPhase::Fixing { assignee, branch, .. } if assignee != &lead.agent => Some(Joining {
                    item: item.id(),
                    branch: branch.clone(),
                }),
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => None,
            })
            .collect()
    }

    /// Updates the pull request body and comments for reviewers when a fix pass is published.
    async fn update_fix_details(
        &mut self,
        site: Site<'_>,
        pr: &PullRequest,
        fixing: &[ItemId],
        ids: &[ItemId],
        ready: &Ready,
        before: &RemotePullRequest,
    ) -> Result<RemotePullRequest, PublishError> {
        let Site { pulls, team, lead } = site;
        let text = self.pull_text_of(pulls, team, lead, ids, &ready.record).await?;
        let mut update = PullRequestUpdate::default();
        if text.title != before.title {
            update.title = Some(text.title);
        }
        let body = self.disclosed(lead, ready, &text.body, None).await?;
        let body = refresh_harness_files(&self.origin_url_of(&lead.repo, &ready.git).await, &body, &text.body);
        let body = self.link_commits(&lead.repo, &ready.git, &ready.tip, &body).await;
        if body != before.body {
            update.body = Some(body);
        }
        let github = self.github_for(pulls, &lead.repo, &ready.git).await?;
        if update != PullRequestUpdate::default() {
            github.update_pull_request(pr.number, &update).await?;
        }
        let comment = pulls.texts.render(
            AutopilotPrompt::PrUpdate,
            &Variables::new()
                .with("head", ready.tip.as_str())?
                .with("pass", self.fix_passes_of(team, fixing).to_string())?
                .with("gate", ready.record.summary())?,
        )?;
        let comment = self.link_commits(&lead.repo, &ready.git, &ready.tip, &comment).await;
        github.post_comment(pr.number, comment.trim_end()).await?;
        Ok(github.get_pull_request(pr.number).await?)
    }

    /// Updates the pull request `pr` whose items `fixing` were fixed: pushes the branch, tells the reviewers in a comment,
    /// and takes the finished `joining` items whose branches `ready.tip` contains in with it.
    async fn update_pull_request(
        &mut self,
        site: Site<'_>,
        (pr, fixing): (&PullRequest, &[ItemId]),
        joining: &[Joining],
        ready: &Ready,
        now: Timestamp,
    ) -> Result<Attempt, PublishError> {
        let Site { pulls, team, lead } = site;
        let member_fixes = self.member_fix_branches(team, fixing, lead);
        if contained(&ready.git, &member_fixes, &ready.tip).await?.len() != member_fixes.len() {
            return Ok(Attempt::Nothing);
        }
        let joined = contained(&ready.git, joining, &ready.tip).await?;
        let github = self.github_for(pulls, &lead.repo, &ready.git).await?;
        let before = github.get_pull_request(pr.number).await?;
        if before.state != PullState::Open {
            self.forget_conflict_base(team, pr.number);
            if before.state == PullState::Merged {
                self.watch.merged_polled.remove(&(team.clone(), pr.number));
            }
            tracing::info!(
                event = LogEvent::PublishSkipped.as_str(),
                %team,
                pr = %pr.number,
                reason = "pull_request_not_open",
                "publication skipped because the pull request is not open"
            );
            return Ok(Attempt::Nothing);
        }
        // What the reviewers saw is what the harness put in review, not what GitHub carries: a fix may be on `origin`
        // before the harness looks (the agent pushed it, or GitHub showed the harness's own push late). A branch that
        // went in review before the harness kept this is judged by what GitHub carries.
        let recorded = ready.git.reviewed_tip(&pr.branch).await?;
        let reviewed = recorded.clone().unwrap_or_else(|| before.head.clone());
        if reviewed == ready.tip {
            if !lead.done {
                return Ok(Attempt::Nothing);
            }
            let answers = self.unchanged_answers_async(team, fixing).await;
            let budget = if self.parts.state.escalations().sent_back(&lead.task) < GATE_SEND_BACKS {
                Budget::Available
            } else {
                Budget::Exhausted
            };
            match fix_step(Progress::Unchanged(answers), budget) {
                Step::Correct(_) | Step::AskHuman(_) => {
                    return Ok(Attempt::Uncommitted {
                        tip: ready.tip.clone(),
                        reason: pulls.texts.render(
                            AutopilotPrompt::ReviewFixNoCommitReason,
                            &Variables::new().with("tip", ready.tip.as_str())?,
                        )?,
                    });
                }
                Step::Verify => {}
                Step::WaitGate => return Ok(Attempt::Nothing),
            }
        }
        let mut ids = fixing.to_vec();
        ids.extend(joined.iter().copied());
        let ids = self.in_list_order(team, &ids);
        // Only the head the harness itself put in review was checked: what GitHub carries now may have been pushed by
        // the agent, around the check, so it vouches for nothing.
        if let Some(foreign) = self
            .check_per_item_foreign(site, &pr.branch, &ids, (ready, recorded.as_ref()))
            .await?
        {
            return Ok(foreign);
        }
        // A head the checks hold back is not pushed: the reviewers keep the head they reviewed.
        let reviewing = Reviewing {
            items: &ids,
            ready,
            branch: &pr.branch,
            pr: pr.number,
            description: &before.body,
        };
        let stage = Stage::Fixing {
            pr: pr.number,
            pass: NonZeroU32::MIN.saturating_add(count(self.fix_passes_of(site.team, fixing)).saturating_sub(1)),
        };
        if let Some(held) = Box::pin(self.check_before_publish(site, &reviewing, &stage, now)).await? {
            return Ok(Attempt::Held(held));
        }
        let branches = agent_core::decide::publish::PublicationBranches {
            task: &pr.branch,
            part: None,
            pr: Some(&pr.branch),
        };
        carry(
            ready,
            agent_core::decide::publish::RoundPublication::FixPass,
            &branches,
            Some(&before.head),
        )
        .await?;
        self.record_event(
            team,
            self.rounds_of_items(team, &ids),
            HistoryEvent::PullPushed {
                pr: pr.number,
                head: ready.tip.clone(),
            },
        );
        let after = self.update_fix_details(site, pr, fixing, &ids, ready, &before).await?;
        Ok(Attempt::Published(Published {
            pr: pr.clone(),
            gated: ready.tip.clone(),
            carried: after.head,
            items: ids,
        }))
    }

    /// Refreshes descriptions independently of publication, including file-only changes during review.
    pub(super) async fn refresh_descriptions(&mut self, pulls: &Pulls, team: &TeamId) -> Result<(), PublishError> {
        let found = self.parts.state.team(team).ok_or(PublishError::Lost)?;
        let mut open = std::collections::BTreeMap::new();
        for item in found.items() {
            let pr = match item.phase() {
                ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } | ItemPhase::Fixing { pr, .. } => pr,
                ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => continue,
            };
            open.entry(pr.number)
                .or_insert_with(|| (pr.clone(), Vec::new()))
                .1
                .push(item.id());
        }
        if open.is_empty() {
            return Ok(());
        }
        for (number, (pr, ids)) in open {
            let publisher_task = {
                let found = self.parts.state.team(team).ok_or(PublishError::Lost)?;
                publisher_of_pr(found, &pr)
            };
            let Some(publisher_task) = publisher_task else {
                super::merges::warn_without_publisher(team, &pr);
                continue;
            };
            let publisher = self.publisher_of(team, &publisher_task)?;
            let Some(record) = self.parts.store.load_gate_record(&publisher.task).await? else {
                continue;
            };
            let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
            let github = self.github_for(pulls, &publisher.repo, &git).await?;
            let remote = github.get_pull_request(number).await?;
            if remote.state != agent_runtime::github::PullState::Open || remote.head != record.result.head {
                continue;
            }
            let ready = Ready {
                git: git.clone(),
                tip: remote.head.clone(),
                record: record.clone(),
            };
            // A lead's file is taken over only once its run has ended: while the run is live the copy keeps the text of the
            // last intake, and the next look after the run takes the change.
            if self.running_task_of(&publisher.agent).as_ref() != Some(&publisher.task) {
                self.parts.store.intake_run_inputs(&publisher.task).await?;
            }
            let base = if self.in_merge_conflict(team, &ids)
                || self.watch.conflict_bases.contains_key(&(team.clone(), number))
            {
                Some(
                    self.conflict_base_tip((team.clone(), number), &publisher.repo, &git)
                        .await?,
                )
            } else {
                None
            };
            let text = self.pull_text_of(pulls, team, &publisher, &ids, &record).await?;
            let body = self.disclosed(&publisher, &ready, &text.body, base).await?;
            let body = refresh_harness_files(&self.origin_url_of(&publisher.repo, &git).await, &body, &text.body);
            let body = self.link_commits(&publisher.repo, &git, &remote.head, &body).await;
            if body != remote.body {
                github
                    .update_pull_request(
                        number,
                        &PullRequestUpdate {
                            body: Some(body),
                            ..PullRequestUpdate::default()
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// Renders only the harness header, so authored file disclosures remain distinguishable.
    pub(super) fn harness_text_of(
        &self,
        pulls: &Pulls,
        team_id: &TeamId,
        repo: &RepoName,
        ids: &[ItemId],
        record: &GateRecord,
    ) -> Result<crate::daemon::pr::PullText, PublishError> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| PublishError::RepoGone { repo: repo.clone() })?;
        Ok(pull_text(&pulls.texts, team, repo, ids, record)?)
    }

    /// Reads the item's bounded contribution, falling back only when its file is missing.
    pub(super) async fn lead_description_of(
        &self,
        task: &TaskId,
        item: Option<ItemId>,
    ) -> Result<String, PublishError> {
        use crate::daemon::pr::description::{LEAD_DESCRIPTION_FILE, MAX_DESCRIPTION_BYTES, lead_description_file};

        // The run's description is read through its copy in the records directory, taken when the run ended.
        let directory = self.parts.store.home().records_dir(task);
        let file = lead_description_file(item);
        let fallback = (file != LEAD_DESCRIPTION_FILE).then_some(LEAD_DESCRIPTION_FILE);
        for name in std::iter::once(file.as_str()).chain(fallback) {
            let path = directory.join(name);
            let contribution = agent_runtime::text_file::read_text_file(&path, MAX_DESCRIPTION_BYTES)
                .await
                .map_err(|source| PublishError::Description { path, source })?;
            if let Some(contribution) = contribution {
                return Ok(crate::daemon::pr::description::lead_sections(&contribution.text));
            }
            // No copy: the intake refused the run's file, or the run wrote none. The run's own file is read only to report
            // a refusal, so that an unreadable description is not published as empty; its text is never taken from it.
            let live = self.parts.store.home().task_dir(task).join(name);
            agent_runtime::text_file::read_run_input(&live, MAX_DESCRIPTION_BYTES)
                .await
                .map_err(|source| PublishError::Description { path: live, source })?;
        }
        Ok(String::new())
    }

    /// The size of the pull request from `base` to `head` outside tests and the repository's size-exclude paths,
    /// counted once for each base tip, head and pattern lists while the daemon runs. The base is resolved to its tip
    /// first, so a base that moved is counted anew; a failed count is not remembered.
    async fn size_of(
        &self,
        repo: &RepoName,
        git: &Git,
        base: &Revision,
        head: &CommitId,
        tests: &PathPatterns,
    ) -> Result<usize, PublishError> {
        let tip = git.rev_parse(base).await?;
        let default_exclude = default_size_exclude();
        let size_exclude = self
            .parts
            .settings
            .config
            .repo(repo)
            .map_or(&default_exclude, |config| &config.size_exclude);
        let patterns = tests
            .as_slice()
            .iter()
            .map(|pattern| pattern.as_str().to_owned())
            .collect();
        let excluded = size_exclude
            .as_slice()
            .iter()
            .map(|pattern| pattern.as_str().to_owned())
            .collect();
        let key = (repo.clone(), tip.clone(), head.clone(), patterns, excluded);
        if let Some(size) = self.git_memo.sizes.get(&key) {
            return Ok(size);
        }
        let size = git
            .pull_request_size_with_exclusions(&Revision::Commit(tip), head, tests, size_exclude)
            .await?;
        self.git_memo.sizes.insert(key, size);
        Ok(size)
    }

    /// The title and the description of the pull request of `ids`, which `publisher` publishes.
    ///
    /// `record` is the gate of `publisher`, and the previous gate and the contribution are read from
    /// `publisher` too: in a per-item team the holder of an item publishes it, not the lead.
    pub(super) async fn pull_text_of(
        &self,
        pulls: &Pulls,
        team_id: &TeamId,
        publisher: &Lead,
        ids: &[ItemId],
        record: &GateRecord,
    ) -> Result<crate::daemon::pr::PullText, PublishError> {
        let repo = &publisher.repo;
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| PublishError::RepoGone { repo: repo.clone() })?;
        let git = self.worktree_git(repo, &publisher.task, &publisher.agent)?;
        let mut contribution = self.lead_description_of(&publisher.task, ids.first().copied()).await?;
        if contribution.is_empty() {
            contribution = pulls.texts.render(AutopilotPrompt::PrNoLead, &Variables::new())?;
        }
        let cached = self
            .pull_request_of_items(team_id, ids)
            .and_then(|pr| self.watch.conflict_bases.get(&(team_id.clone(), pr.number)));
        let base = if let Some(commit) = cached {
            Revision::Commit(commit.clone())
        } else {
            let base = self.base_branch(repo)?;
            Revision::Commit(self.base_tip(repo, &git, &base).await?)
        };
        let empty = PathPatterns::default();
        let tests = self
            .parts
            .settings
            .config
            .repo(repo)
            .and_then(|repo| repo.checks.as_ref())
            .map_or(&empty, |checks| &checks.test_paths);
        let size = self.size_of(repo, &git, &base, &record.result.head, tests).await?;
        let previous = self.parts.store.previous_gate_record(&publisher.task).await?;
        let measured = crate::daemon::pr::description::measured_sections_in(
            &pulls.texts,
            size,
            record,
            previous.as_ref(),
            self.parts.zone,
        )?;
        let mut text = self.harness_text_of(pulls, team_id, repo, ids, record)?;
        let allowed = if team.allowances().is_empty() {
            None
        } else {
            let merge_base = git
                .merge_base(&base, &Revision::Commit(record.result.head.clone()))
                .await?;
            let files = git.range_changes(&merge_base, &record.result.head).await?;
            crate::daemon::pr::description::allowed_section(&pulls.texts, &files, team.allowances())?
        };
        let human_allowed = match self.parts.store.load_checks_record(&publisher.task).await {
            Ok(Some(record)) => crate::daemon::pr::description::allowed_by_human_section(&pulls.texts, &record, ids)?,
            Ok(None) => None,
            Err(error) => {
                // The description still publishes: an unreadable record only leaves out the human allowances.
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %publisher.task,
                    error = %error_chain(&error),
                    "the checks record cannot be read for the pull request description"
                );
                None
            }
        };
        let mut crew = Vec::new();
        for (_, member) in team.crew().roster() {
            crew.push((member.task().clone(), member.agent().name().parse::<AgentName>()?));
        }
        let (requests, with_summaries) = self.requests_of_crew(&crew).await?;
        let worker_steps = crate::daemon::pr::description::worker_steps_section(&pulls.texts, &requests)?;
        let returned_steps = crate::daemon::pr::description::returned_steps_section(&pulls.texts, &with_summaries)?;
        text.body = [text.body.trim_end(), contribution.trim(), &measured].join("\n\n");
        for section in [allowed, human_allowed, worker_steps, returned_steps]
            .into_iter()
            .flatten()
        {
            text.body.push_str("\n\n");
            text.body.push_str(section.trim_end());
        }
        Ok(text)
    }

    /// The requests for workers of every task of a crew, as the bus lists them, and again with the summary of each
    /// request that came back to its requester and names a step (empty for the others).
    async fn requests_of_crew(
        &self,
        crew: &[(TaskId, AgentName)],
    ) -> Result<
        (
            Vec<(AgentName, Vec<TaskRequest>)>,
            Vec<(AgentName, Vec<RequestWithSummary>)>,
        ),
        PublishError,
    > {
        let mut requests = Vec::new();
        let mut with_summaries = Vec::new();
        for (task, requester) in crew {
            let bus_error = |source| PublishError::Bus {
                task: task.clone(),
                source,
            };
            let of_task = self.parts.bus.helper_dump(task).await.map_err(bus_error)?;
            let mut read = Vec::with_capacity(of_task.len());
            for request in &of_task {
                let summary = match (&request.status, request.step) {
                    (DelegationStatus::Failed, Some(_)) => {
                        self.parts.bus.helper_get(request.id).await.map_err(bus_error)?.summary
                    }
                    _ => String::new(),
                };
                read.push((request.clone(), summary));
            }
            with_summaries.push((requester.clone(), read));
            requests.push((requester.clone(), of_task));
        }
        Ok((requests, with_summaries))
    }

    /// The branch the pull requests of `repo` are made against.
    pub(in crate::daemon::owner) fn base_branch(&self, repo: &RepoName) -> Result<BranchName, PublishError> {
        self.parts
            .settings
            .config
            .repo(repo)
            .map(|configured| configured.base_branch.clone())
            .ok_or_else(|| PublishError::RepoGone { repo: repo.clone() })
    }

    /// `ids` in the order of the task list of `team`.
    pub(super) fn in_list_order(&self, team: &TeamId, ids: &[ItemId]) -> Vec<ItemId> {
        self.parts.state.team(team).map_or_else(Vec::new, |found| {
            found
                .items()
                .iter()
                .map(agent_core::state::ItemProgress::id)
                .filter(|id| ids.contains(id))
                .collect()
        })
    }

    /// How many fix passes the first of `items` has had.
    pub(super) fn fix_passes_of(&self, team: &TeamId, items: &[ItemId]) -> usize {
        items
            .first()
            .and_then(|first| self.parts.state.team(team).and_then(|found| found.item(*first)))
            .map_or(0, |progress| progress.fix_passes().len())
    }

    /// How many review passes `items` of `team` have completed before their current one: their fix passes and the merge
    /// conflict passes they have spent.
    pub(super) fn review_passes_of(&self, team: &TeamId, items: &[ItemId]) -> usize {
        items
            .iter()
            .filter_map(|id| self.parts.state.team(team).and_then(|found| found.item(*id)))
            .map(agent_core::state::ItemProgress::completed_review_passes)
            .max()
            .unwrap_or(0)
    }

    /// The items of `published` for which the round machine agrees that the pull request carries the commit the gate passed
    /// on; the others are looked at again.
    fn confirmed(&self, team_id: &TeamId, publication: &Publication, published: &Published) -> Vec<ItemId> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Vec::new();
        };
        let policy = RoundPolicy::new(team.merge(), self.config_for_team(team_id).review());
        let mut confirmed = Vec::new();
        for id in &published.items {
            let stage = match (&publication.publish, team.item(*id)) {
                (Publish::Update { fixing, .. }, Some(progress)) if fixing.contains(id) => Stage::Fixing {
                    pr: published.pr.number,
                    pass: NonZeroU32::MIN.saturating_add(count(progress.fix_passes().len()).saturating_sub(1)),
                },
                _ => Stage::First,
            };
            let publishing = RoundState::Publishing {
                stage,
                head: published.gated.clone(),
            };
            let event = RoundEvent::PullRequestPublished {
                pr: published.pr.number,
                head: published.carried.clone(),
            };
            match publishing.transition(&event, policy) {
                Ok(_) => confirmed.push(*id),
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GithubCallFailed.as_str(),
                        team = %team_id,
                        item = %id,
                        error = %error_chain(&error),
                        "a pull request does not carry what the gate passed: it is looked at again"
                    );
                }
            }
        }
        confirmed
    }

    /// Records that the items of `published` are in review, after the round machine checked that the pull request carries
    /// the commit the gate passed on. Returns whether any item went in review.
    pub(super) fn record_publication(
        &mut self,
        team_id: &TeamId,
        publication: &Publication,
        published: &Published,
        look: &mut Look,
    ) -> Result<bool, OwnerError> {
        let confirmed = self.confirmed(team_id, publication, published);
        let min_first_full_reviews = self.config_for_team(team_id).review().min_first_full_reviews();
        // A joining item shares the PR ledger, including the legacy protocol and existing comment ID.
        let findings = match &publication.publish {
            Publish::Open { .. } => Some(agent_core::state::Findings::verifying(min_first_full_reviews)),
            Publish::Update { fixing, .. } => fixing
                .first()
                .and_then(|id| self.parts.state.team(team_id)?.item(*id)?.findings())
                .cloned(),
        };
        let in_review = !confirmed.is_empty();
        for id in confirmed {
            let mut team_mut = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let mut item = team_mut.item_mut(id).ok_or_else(|| OwnerError::LostItem {
                team: team_id.clone(),
                item: id,
            })?;
            item.advance(ItemPhase::InReview {
                pr: published.pr.clone(),
                reviews: Vec::new(),
            })
            .map_err(|source| OwnerError::Item {
                team: team_id.clone(),
                item: id,
                source,
            })?;
            // An item that was being fixed has its pull request already; the others have it opened for them now.
            let opened = !matches!(&publication.publish, Publish::Update { fixing, .. } if fixing.contains(&id));
            if opened && let Some(findings) = &findings {
                item.start_findings();
                if let Some(ledger) = item.findings_mut() {
                    ledger.clone_from(findings);
                }
            }
            let round = self.round_of_item(team_id, id)?;
            if opened {
                look.events.push(EventKind::PullRequestOpened {
                    team: team_id.clone(),
                    item: id,
                    round: round.clone(),
                    pr: published.pr.number,
                });
            }
            look.events.push(EventKind::ItemStatus {
                team: team_id.clone(),
                item: id,
                round: round.clone(),
                status: agent_core::status::ItemStatus::InReview,
            });
            look.changed = true;
            let span = tracing::error_span!("round", team = %team_id, rounds = %round);
            let _entered = span.enter();
            tracing::info!(
                event = LogEvent::ItemPhaseChanged.as_str(),
                team = %team_id,
                item = %id,
                phase = "in_review",
                pr = %published.pr.number,
                "an item is in review"
            );
        }
        Ok(in_review)
    }

    /// Keeps `tip` as what the reviewers of `branch` were asked to look at. A tip that cannot be kept costs at most a fix
    /// that waits for the next commit of the lead, so the round goes on; git said why in the log.
    async fn note_reviewed(&self, lead: &Lead, branch: &BranchName, tip: &CommitId) {
        let kept = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => git.record_reviewed(branch, tip).await.map_err(PublishError::from),
            Err(error) => Err(error),
        };
        if let Err(error) = kept {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                branch = %branch,
                reason = %error_chain(&error),
                "what the reviewers were asked to look at cannot be kept"
            );
        }
    }

    /// Where the gate the harness started by itself for `task` is, for the branch tip `tip`. A gate that is over is taken
    /// off the service: one that ran is remembered with its tip, one that could not run is forgotten and started again.
    pub(super) fn own_gate_state(&mut self, task: &TaskId, tip: &CommitId) -> Own {
        let over = match self.watch.own_gates.get_mut(task) {
            Some(OwnGate::Running {
                tip: started,
                retry,
                answer,
            }) => match answer.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return Own::Running,
                Ok(Ok(_)) => Some(Ok((started.clone(), *retry))),
                Ok(Err(failure)) => Some(Err(failure.message)),
                Err(oneshot::error::TryRecvError::Closed) => {
                    Some(Err("the gate service ended before it answered".to_owned()))
                }
            },
            Some(OwnGate::Ran { .. }) | None => None,
        };
        match over {
            Some(Ok((started, retry))) => {
                self.watch
                    .own_gates
                    .insert(task.clone(), OwnGate::Ran { tip: started, retry });
            }
            Some(Err(reason)) => {
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    task = %task,
                    %reason,
                    "the gate the harness runs for a lead that is done did not run: it is started again"
                );
                self.watch.own_gates.remove(task);
            }
            None => {}
        }
        match self.watch.own_gates.get(task) {
            Some(OwnGate::Ran { tip: ran, retry }) if ran == tip => Own::Ran { retry: *retry },
            Some(OwnGate::Ran { .. } | OwnGate::Running { .. }) | None => Own::NotRun,
        }
    }

    /// Starts the gate of `task` for the branch tip `tip`: nobody ran one, and the lead says it is done; or, with `retry`,
    /// one did not pass there and is run once more.
    pub(super) fn start_own_gate(&mut self, task: &TaskId, tip: &CommitId, retry: bool) {
        match self.own_gate(task) {
            Ok(answer) => {
                tracing::info!(
                    event = LogEvent::ChecksDecided.as_str(),
                    outcome = if retry { "gate_retried" } else { "gate_started" },
                    task = %task,
                    tip = %tip,
                    "the lead is done and no gate passed at the tip of its branch: the harness runs the gate"
                );
                self.watch.own_gates.insert(
                    task.clone(),
                    OwnGate::Running {
                        tip: tip.clone(),
                        retry,
                        answer,
                    },
                );
            }
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    task = %task,
                    reason = %failure.message,
                    "the gate the harness runs for a lead that is done cannot be started: it is tried again"
                );
            }
        }
    }

    /// A fix pass claimed a fix but handed back the reviewed commit: reopens its fix answers while send-backs remain
    /// and sends the lead back, or holds it for the human after [`GATE_SEND_BACKS`] times.
    async fn send_back_uncommitted(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        (tip, reason): (&CommitId, String),
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        // Only a lead that is really sent back may answer again: one held for the human has no run to read it.
        if self.parts.state.escalations().sent_back(&site.lead.task) < GATE_SEND_BACKS
            && let Publish::Update { fixing, .. } = &publication.publish
        {
            self.reopen_fix_answers(site.team, fixing);
        }
        let back = Back {
            count: Count::Told,
            prompt: AutopilotPrompt::ReviewFixNoCommit,
            variables: vec![("tip", tip.to_string())],
            outcome: "fix_without_commit",
            told: reason,
            undone: include_str!("../../../../../../prompts/harness/review/fix-no-commit-undone.md"),
        };
        self.send_lead_back(site, publication, tip, &back, now, look).await
    }

    /// The lead is done and the gate has not passed at the tip of its branch: it is sent back with the reason, and after
    /// [`GATE_SEND_BACKS`] times the human is told.
    async fn send_back_for_gate(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        (tip, hold): (&CommitId, &GateHold),
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let mut back = Back {
            count: Count::Told,
            prompt: AutopilotPrompt::GateNotPassed,
            variables: vec![("reason", hold.to_string())],
            outcome: "gate_sent_back",
            told: format!(
                "the gate has not passed at the tip of the branch {}: {hold}",
                publication.head_branch
            ),
            undone: "a gate that passes",
        };
        if let Some(record) = self.parts.store.load_gate_record(&site.lead.task).await?
            && &record.result.head == tip
            && let agent_core::state::GateOutcome::TestCensusMismatch { listed, ran, skipped } = record.result.outcome
        {
            back.prompt = AutopilotPrompt::GateTestCensusMismatch;
            back.variables = vec![
                ("listed", listed.to_string()),
                (
                    "ran",
                    ran.map_or_else(|| "unknown".to_owned(), |count| count.to_string()),
                ),
                (
                    "skipped",
                    skipped.map_or_else(|| "unknown".to_owned(), |count| count.to_string()),
                ),
                ("log", record.result.log.as_path().display().to_string()),
            ];
            back.outcome = "test_census_mismatch";
        }
        self.send_lead_back(site, publication, tip, &back, now, look).await
    }

    /// The lead is done and no gate has passed at the tip of the item's `branch`, while its worktree has `checked_out` out:
    /// the harness pushes nothing and the lead is sent back to switch to the branch and run the gate there, and after
    /// [`GATE_SEND_BACKS`] times the human is told.
    async fn send_back_to_branch(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        (tip, branch, checked_out): (&CommitId, &BranchName, &str),
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        tracing::warn!(
            event = LogEvent::PublishOffBranch.as_str(),
            team = %site.team,
            task = %site.lead.task,
            branch = %branch,
            checked_out,
            tip = %tip,
            "the branch of the item has no gate at its tip and the worktree has another branch out: nothing is pushed"
        );
        let back = Back {
            count: Count::Silent,
            prompt: AutopilotPrompt::ReviewOffBranch,
            variables: vec![("checked_out", checked_out.to_owned())],
            outcome: "off_branch",
            told: format!(
                "the worktree has {checked_out} out, and no gate has passed at the tip of the branch {branch}."
            ),
            undone: "its worktree on the branch and a gate that passes there",
        };
        self.send_lead_back(site, publication, tip, &back, now, look).await
    }

    /// The lead is done, the gate passed, and its branch contains the branch of none of the finished items in `missing`:
    /// it is sent back to merge them, and after [`GATE_SEND_BACKS`] times the human is told.
    async fn send_back_to_join(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        (tip, missing): (&CommitId, &[Joining]),
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        debug_assert!(
            self.parts
                .state
                .team(site.team)
                .is_none_or(|found| found.publication() != PublicationMode::PerItem),
            "BranchNotJoined is never sent for a PerItem team"
        );
        let lines: Vec<String> = missing
            .iter()
            .map(|joining| format!("- item {}: `{}`", joining.item, joining.branch))
            .collect();
        let named: Vec<String> = missing
            .iter()
            .map(|joining| format!("item {}: {}", joining.item, joining.branch))
            .collect();
        let back = Back {
            count: Count::Told,
            prompt: AutopilotPrompt::BranchNotJoined,
            variables: vec![("missing", lines.join("\n"))],
            outcome: "not_joined_sent_back",
            told: format!(
                "the gate passed, but the branch {} contains the branch of none of the finished items ({}).",
                publication.head_branch,
                named.join("; ")
            ),
            undone: "their branches merged",
        };
        self.send_lead_back(site, publication, tip, &back, now, look).await
    }

    /// Collects the branches of every other active item across all teams on `repo` (in `InProgress`, `InReview`,
    /// `Fixing`, or `Approved`), each with whether a pull request carries it already: an item in progress is still in
    /// work; an item in review, approved or being fixed is published, both its fix branch and its pull request's. The
    /// part branches are among them: the phase of a split item names the branch of its part in work, and a part
    /// already merged is on the base, so none of its commits is foreign.
    pub(super) fn other_item_branches(
        &self,
        team_id: &TeamId,
        repo: &RepoName,
        current_items: &[ItemId],
        head_branch: &BranchName,
    ) -> Vec<OtherItem> {
        let mut branches: BTreeMap<BranchName, OtherStage> = BTreeMap::new();
        for team in self.parts.state.teams() {
            if team.repo() != repo {
                continue;
            }
            for item in team.items() {
                if team.id() == team_id && current_items.contains(&item.id()) {
                    continue;
                }
                let mut item_branches: Vec<(&BranchName, OtherStage)> = Vec::new();
                match item.phase() {
                    ItemPhase::InProgress { branch, .. } => item_branches.push((branch, OtherStage::InWork)),
                    ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => {
                        item_branches.push((&pr.branch, OtherStage::Published));
                    }
                    ItemPhase::Fixing { branch, pr, .. } => {
                        item_branches.push((branch, OtherStage::Published));
                        if &pr.branch != branch {
                            item_branches.push((&pr.branch, OtherStage::Published));
                        }
                    }
                    ItemPhase::Pending | ItemPhase::Done { .. } => continue,
                }
                for (branch, stage) in item_branches {
                    if branch == head_branch {
                        continue;
                    }
                    // A branch two items name is published when either of them has published it.
                    let known = branches.entry(branch.clone()).or_insert(stage);
                    if stage == OtherStage::Published {
                        *known = OtherStage::Published;
                    }
                }
            }
        }
        branches
            .into_iter()
            .map(|(branch, stage)| OtherItem { branch, stage })
            .collect()
    }

    /// For a `PerItem` team, checks whether `ready.tip` carries commits from another active item branch or a merge of a
    /// branch other than `origin/<base>`; `published` is the head of the item's own pull request that the harness put in
    /// review (`None` before it is opened, or when the harness kept none), whose commits are the item's own. Always returns `Ok(None)` for `Integration` teams.
    async fn check_per_item_foreign(
        &self,
        site: Site<'_>,
        head_branch: &BranchName,
        ids: &[ItemId],
        (ready, published): (&Ready, Option<&CommitId>),
    ) -> Result<Option<Attempt>, PublishError> {
        let Some(team) = self.parts.state.team(site.team) else {
            return Ok(None);
        };
        if team.publication() != PublicationMode::PerItem {
            return Ok(None);
        }
        let base_branch = self.base_branch(&site.lead.repo)?;
        let base = Revision::Commit(self.base_tip(&site.lead.repo, &ready.git, &base_branch).await?);
        let others = self.other_item_branches(site.team, &site.lead.repo, ids, head_branch);
        let checked = CheckedTip {
            tip: ready.tip.clone(),
            published: published.cloned(),
        };
        let foreign = ready.git.foreign_commits_of(&base, &checked, &others).await?;
        if foreign.is_empty() {
            return Ok(None);
        }
        // Only send the holder back when it is waiting after a finished run (`STATUS: DONE`). While it is already
        // queued or running its rebuild turn, do not push and do not send it back a second time.
        let waiting = self
            .parts
            .state
            .find_task(&site.lead.task)
            .is_some_and(|found| found.member.status() == TaskStatus::Waiting);
        if !site.lead.done || !waiting {
            return Ok(Some(Attempt::Nothing));
        }
        Ok(Some(Attempt::ForeignCommits {
            tip: ready.tip.clone(),
            base: base_branch,
            items: ids.to_vec(),
            foreign,
        }))
    }

    /// A `PerItem` branch carries foreign commits or a non-base merge: nothing is pushed, `publish_foreign_commits` is
    /// logged, and the holder is sent back with `AutopilotPrompt::ForeignCommits` (or held for the human after
    /// [`GATE_SEND_BACKS`] refusals).
    async fn send_back_foreign_commits(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        (tip, base, items, foreign): (&CommitId, &BranchName, &[ItemId], &Foreign),
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let item_label = items.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        tracing::warn!(
            event = LogEvent::PublishForeignCommits.as_str(),
            team = %site.team,
            item = %item_label,
            from_items = foreign.from_items.len(),
            merges = foreign.merges.len(),
            "the PerItem branch carries foreign commits or a non-base merge: nothing is pushed"
        );
        let commits = format_foreign_commits(foreign);
        let back = Back {
            count: Count::Silent,
            prompt: AutopilotPrompt::ForeignCommits,
            variables: vec![("base", base.to_string()), ("commits", commits)],
            outcome: "foreign_commits",
            told: format!(
                "the branch {} carries {} commit(s) from other items and {} non-base merge(s).",
                publication.head_branch,
                foreign.from_items.len(),
                foreign.merges.len()
            ),
            undone: "removing the foreign commits",
        };
        self.send_lead_back(site, publication, tip, &back, now, look).await
    }

    /// Sends the lead, which is done, back to its branch with the text of `back`; after [`GATE_SEND_BACKS`] times in a row
    /// the human is told once instead, and the lead waits for them.
    async fn send_lead_back(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        tip: &CommitId,
        back: &Back,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let Site { pulls, team, lead } = site;
        let sent = self.parts.state.escalations().sent_back(&lead.task);
        if sent >= GATE_SEND_BACKS {
            self.parts.state.escalations_mut().hold_for_human(lead.task.clone());
            self.save().await?;
            let announcement = Announcement::GateNotPassed {
                team: team.clone(),
                branch: publication.head_branch.clone(),
                tip: tip.clone(),
            };
            if self.watch.announced.insert(announcement) {
                let reason = format!(
                    "{} The lead was sent back {sent} times and ended again without {}; it waits for you.",
                    back.told, back.undone
                );
                let values = Variables::new()
                    .with("team", team.as_str())
                    .and_then(|values| values.with("items", items_of(publication).join(", ")))
                    .and_then(|values| values.with("reason", &reason));
                let items = items_of(publication);
                let round_ids = self.open_publication_rounds(team, &items);
                let rounds = round_ids.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
                let values = values
                    .and_then(|v| v.with("rounds", rounds))
                    .and_then(|v| v.with("task", lead.task.as_str()));
                self.tell_human(pulls, AutopilotNotice::HandoverHeld, values, lead, now);
                // Every round of a joint publication waits for the human, not only the lead's newest one.
                match Timestamp::now(&self.parts.clock) {
                    Ok(at) => {
                        for round in &round_ids {
                            self.queue_checkpoint(
                                at,
                                team,
                                round,
                                CheckpointCause::WaitsForHuman,
                                Some(&lead.task),
                                None,
                            );
                        }
                    }
                    Err(error) => {
                        for round in &round_ids {
                            tracing::warn!(
                                event = LogEvent::CheckpointFailed.as_str(),
                                team = %team,
                                round = %round,
                                task = %lead.task,
                                cause = %CheckpointCause::WaitsForHuman,
                                error = %error_chain(&error),
                                "the clock gives no time for a checkpoint: it is not taken, the round goes on"
                            );
                        }
                    }
                }
            }
            return Ok(());
        }
        let sent = sent.saturating_add(1);
        let mut values = Variables::new().with("branch", publication.head_branch.as_str());
        for (name, value) in &back.variables {
            values = values.and_then(|vars| vars.with(name, value.as_str()));
        }
        let text = values
            .and_then(|values| match back.count {
                Count::Told => values
                    .with("sent", sent.to_string())
                    .and_then(|values| values.with("limit", GATE_SEND_BACKS.to_string())),
                Count::Silent => Ok(values),
            })
            .map_err(PublishError::from)
            .and_then(|values| Ok(pulls.texts.render(back.prompt, &values)?));
        let text = match text {
            Ok(text) => text,
            Err(error) => return self.publish_failed(site, publication, &error, now, look).await,
        };
        tracing::info!(
            event = LogEvent::ChecksDecided.as_str(),
            outcome = back.outcome,
            team = %team,
            task = %lead.task,
            tip = %tip,
            sent,
            reason = %back.told,
            "the lead is done and its branch cannot be published as it is: it is sent back"
        );
        self.parts.state.escalations_mut().count_send_back(lead.task.clone());
        self.save().await?;
        self.release(&lead.task, Why::Gate(text.trim_end().to_owned()), look)
    }

    /// What follows a branch that could not be published: it is logged, tried again after a while, and the human is told
    /// once.
    pub(super) async fn publish_failed(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        error: &PublishError,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        // A call the stop ended failed for nothing: the publication is tried again after the next start, with no try
        // counted and nobody told.
        if error.is_census_shutdown()
            || matches!(
                error,
                PublishError::GitHub(agent_runtime::github::GitHubError::Stopped { .. })
            )
        {
            return Ok(());
        }
        if let PublishError::RepoGone { repo } = error {
            tracing::error!(
                event = LogEvent::ConfigurationNameMissing.as_str(),
                team = %site.team,
                kind = "repo",
                name = %repo,
                "a repository in the state is gone from the configuration"
            );
        }
        let reason = error_chain(error);
        let item_ids = item_ids_of(publication);
        if self
            .parts
            .state
            .find_task(&site.lead.task)
            .is_some_and(|found| found.member.open_question().is_some())
        {
            return Ok(());
        }
        let mut max_tries = 0;
        self.each_item(site.team, &item_ids, |item| {
            let tries = item.record_publish_try();
            if tries > max_tries {
                max_tries = tries;
            }
            Ok(())
        })?;
        let limit = self.parts.settings.config_for(&site.lead.repo).publish().tries;
        let step = agent_core::decide::publish::publish_tries_step(max_tries, limit);
        log_decision(
            "publish_tries_step",
            &format!("tries={max_tries}, limit={limit}"),
            &format!("{step:?}"),
        );
        match step {
            agent_core::decide::publish::PublishTriesStep::Retry => {
                self.retry_publish(site, publication, &reason, (max_tries, limit), now)?;
                self.save().await?;
            }
            agent_core::decide::publish::PublishTriesStep::TellLead => {
                let prompt = match error {
                    PublishError::RewrittenBranchRefused { .. } => AutopilotPrompt::RewrittenBranch,
                    PublishError::GitHub(_)
                    | PublishError::Release(_)
                    | PublishError::Git(_)
                    | PublishError::Census { .. }
                    | PublishError::Bus { .. }
                    | PublishError::Findings(_)
                    | PublishError::Commit(_)
                    | PublishError::Path { .. }
                    | PublishError::Description { .. }
                    | PublishError::SecurityDocument { .. }
                    | PublishError::Origin(_)
                    | PublishError::Store(_)
                    | PublishError::Text(_)
                    | PublishError::Render(_)
                    | PublishError::TeamText(_)
                    | PublishError::Variable(_)
                    | PublishError::Round(_)
                    | PublishError::RepoGone { .. }
                    | PublishError::Id(_)
                    | PublishError::Name(_)
                    | PublishError::Branch(_)
                    | PublishError::Notification(_)
                    | PublishError::NoticeCatalog(_)
                    | PublishError::Checks(_)
                    | PublishError::Questions(_)
                    | PublishError::SetAside(_)
                    | PublishError::Write(_)
                    | PublishError::QuestionNumbers
                    | PublishError::Reviewer(_)
                    | PublishError::Asking(_)
                    | PublishError::Replacing(_)
                    | PublishError::Refused { .. }
                    | PublishError::Lost
                    | PublishError::Owner(_)
                    | PublishError::ProducedSentBack(_) => AutopilotPrompt::PublishFailed,
                };
                self.tell_lead_publish_failed(site, publication, &reason, (max_tries, limit), look, prompt)?;
                self.save().await?;
            }
            agent_core::decide::publish::PublishTriesStep::AskHuman => {
                self.ask_human_publish_failed(site, publication, &reason, (max_tries, limit), now)
                    .await?;
            }
        }
        Ok(())
    }

    /// Registers a question file left between atomic creation and the state commit.
    pub(super) async fn recover_publish_question(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        now: Timestamp,
    ) -> Result<bool, OwnerError> {
        let Some(team) = self.parts.state.team(site.team) else {
            return Ok(false);
        };
        let Some(found) = self.parts.state.find_task(&site.lead.task) else {
            return Ok(false);
        };
        if !matches!(found.member.status(), TaskStatus::Waiting | TaskStatus::Failed)
            || found.member.open_question().is_some()
        {
            return Ok(false);
        }
        let tries = item_ids_of(publication).iter().try_fold(0, |largest, id| {
            let item = team.item(*id).ok_or_else(|| OwnerError::LostItem {
                team: site.team.clone(),
                item: *id,
            })?;
            Ok::<_, OwnerError>(largest.max(item.publish_tries()))
        })?;
        let limit = self.parts.settings.config_for(&site.lead.repo).publish().tries;
        if agent_core::decide::publish::publish_tries_step(tries, limit)
            != agent_core::decide::publish::PublishTriesStep::AskHuman
        {
            return Ok(false);
        }
        let number = super::super::start::next_number(found.member).ok_or_else(|| OwnerError::QuestionNumbers {
            task: site.lead.task.clone(),
        })?;
        let path = self.parts.store.home().questions_file(&site.lead.task, number);
        match crate::daemon::questions::read(&path).await {
            Ok(_) => {}
            Err(crate::daemon::questions::QuestionsProblem::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(false);
            }
            Err(source) => {
                return Err(PublishQuestionError::Read {
                    task: site.lead.task.clone(),
                    path,
                    source,
                }
                .into());
            }
        }
        self.ask_human_publish_failed(
            site,
            publication,
            "recovering an interrupted publication question",
            (tries, limit),
            now,
        )
        .await?;
        Ok(true)
    }

    /// Retries publication later, telling the human once if not yet announced.
    fn retry_publish(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        reason: &str,
        (tries, limit): (u32, u32),
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        tracing::warn!(
            event = LogEvent::GithubCallFailed.as_str(),
            team = %site.team,
            branch = %publication.head_branch,
            tries,
            limit,
            %reason,
            "a branch cannot be published: it is tried again in a minute"
        );
        let retry = Timestamp::from_utc(now.as_utc().saturating_add(PUBLISH_BACKOFF))?;
        let key = (site.team.clone(), publication.head_branch.clone());
        self.watch.retry_at.insert(key, retry);
        let announcement = Announcement::PublishFailed {
            team: site.team.clone(),
            branch: publication.head_branch.clone(),
        };
        if self.watch.announced.insert(announcement) {
            let values = Variables::new()
                .with("team", site.team.as_str())
                .and_then(|values| values.with("items", items_of(publication).join(", ")))
                .and_then(|values| values.with("reason", reason));
            self.tell_human(site.pulls, AutopilotNotice::PublishFailed, values, site.lead, now);
        }
        Ok(())
    }

    /// Tells the lead once that publication cannot succeed, releasing it.
    fn tell_lead_publish_failed(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        reason: &str,
        (tries, limit): (u32, u32),
        look: &mut Look,
        prompt: AutopilotPrompt,
    ) -> Result<(), OwnerError> {
        tracing::warn!(
            event = LogEvent::ChecksDecided.as_str(),
            outcome = "publish_failed_lead",
            team = %site.team,
            branch = %publication.head_branch,
            tries,
            limit,
            %reason,
            "publication cannot succeed: telling the lead once"
        );
        let vars = Variables::new()
            .with("branch", publication.head_branch.as_str())
            .and_then(|v| v.with("reason", reason))
            .map_err(|source| PublishQuestionError::Variables {
                task: site.lead.task.clone(),
                source,
            })?;
        let text = site
            .pulls
            .texts
            .render(prompt, &vars)
            .map_err(|source| PublishQuestionError::Render {
                task: site.lead.task.clone(),
                source,
            })?;
        self.release(&site.lead.task, Why::Gate(text.trim_end().to_owned()), look)
    }

    /// Prepares and writes the questions file for publication failure if not already present with answers.
    async fn prepare_publish_question_file(
        &self,
        site: Site<'_>,
        publication: &Publication,
        path: &std::path::Path,
        reason: &str,
    ) -> Result<(), PublishQuestionError> {
        super::super::question_files::ensure_records(self.parts.store.home(), &site.lead.task)
            .await
            .map_err(|error| match error {
                super::super::question_files::RecordsDirectoryError::Create {
                    path: directory,
                    source,
                } => PublishQuestionError::Write {
                    task: site.lead.task.clone(),
                    path: path.to_path_buf(),
                    source: agent_runtime::text_file::ReplaceError::Write {
                        path: directory,
                        source,
                    },
                },
            })?;
        let items_text = items_of(publication).join(", ");
        let vars = Variables::new()
            .with("task", site.lead.task.as_str())
            .and_then(|v| v.with("items", &items_text))
            .and_then(|v| v.with("branch", publication.head_branch.as_str()))
            .and_then(|v| v.with("reason", reason))
            .map_err(|source| PublishQuestionError::Variables {
                task: site.lead.task.clone(),
                source,
            })?;
        let text = site
            .pulls
            .texts
            .render(AutopilotPrompt::NoticePublishQuestion, &vars)
            .map_err(|source| PublishQuestionError::Render {
                task: site.lead.task.clone(),
                source,
            })?;
        match agent_runtime::text_file::create_new_text_file(path, &text, 0o600).await {
            Ok(()) => {
                let number = self
                    .parts
                    .state
                    .find_task(&site.lead.task)
                    .and_then(|found| super::super::start::next_number(found.member))
                    .ok_or_else(|| PublishQuestionError::Number {
                        task: site.lead.task.clone(),
                    })?;
                let now = Timestamp::now(&self.parts.clock).map_err(|source| PublishQuestionError::Clock {
                    task: site.lead.task.clone(),
                    source,
                })?;
                super::super::question_files::keep_as_asked(
                    self.parts.store.home(),
                    &site.lead.task,
                    number,
                    &text,
                    now,
                    0o600,
                )
                .await
                .map_err(|source| PublishQuestionError::Write {
                    task: site.lead.task.clone(),
                    path: path.to_path_buf(),
                    source,
                })
            }
            Err(agent_runtime::text_file::ReplaceError::Write { source, .. })
                if source.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                match crate::daemon::questions::read(path).await {
                    Ok(_) => Ok(()),
                    Err(source) => Err(PublishQuestionError::Read {
                        task: site.lead.task.clone(),
                        path: path.to_path_buf(),
                        source,
                    }),
                }
            }
            Err(source) => Err(PublishQuestionError::Write {
                task: site.lead.task.clone(),
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Asks the human once whether to retry publication or stop.
    async fn ask_human_publish_failed(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        reason: &str,
        (tries, limit): (u32, u32),
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        tracing::warn!(
            event = LogEvent::ChecksDecided.as_str(),
            outcome = "publish_failed_human",
            team = %site.team,
            branch = %publication.head_branch,
            tries,
            limit,
            %reason,
            "publication cannot succeed after telling the lead: asking the human once"
        );
        let member = self
            .parts
            .state
            .find_task(&site.lead.task)
            .map(|found| found.member)
            .ok_or_else(|| OwnerError::LostTask {
                task: site.lead.task.clone(),
            })?;
        let number = super::super::start::next_number(member).ok_or_else(|| OwnerError::QuestionNumbers {
            task: site.lead.task.clone(),
        })?;
        let path = self.parts.store.home().questions_file(&site.lead.task, number);

        self.prepare_publish_question_file(site, publication, &path, reason)
            .await?;
        let located = self.locate(&site.lead.task)?;
        let mut events = Vec::new();
        let notice = match self
            .ask(
                &site.lead.task,
                &located,
                now,
                &mut events,
                super::super::QuestionOrigin::Harness,
            )
            .await
            .map_err(|error| match error {
                OwnerError::Question { task, source } => OwnerError::from(PublishQuestionError::State { task, source }),
                other => other,
            })? {
            super::super::Asked::Recorded(notice) => notice,
            super::super::Asked::Unusable { notice, .. } => Some(notice),
        };
        let item_ids = item_ids_of(publication);
        self.each_item(site.team, &item_ids, |item| {
            item.record_publish_question_branch(site.lead.task.clone(), number, now, publication.head_branch.clone());
            Ok(())
        })?;
        self.move_to(&site.lead.task, site.team, TaskStatus::Questions, &mut events)?;
        self.watch_task(&site.lead.task);
        self.commit(&site.lead.task, &located, now, events, notice).await?;
        self.adopt_saved_file(crate::daemon::questions::watch::Saved {
            task: site.lead.task.clone(),
            number,
        })
        .await
    }
}

#[cfg(test)]
#[path = "tests/git_memo_size.rs"]
mod git_memo_size_tests;
#[cfg(test)]
#[path = "tests/joined_pass_readers.rs"]
mod joined_pass_readers_tests;

#[cfg(test)]
#[path = "publish/tests.rs"]
mod tests;
