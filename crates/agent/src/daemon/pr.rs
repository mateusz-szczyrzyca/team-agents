//! Pull requests: which items are published through which branch, and what is written on the pull request.
//!
//! In the integration mode a pull request is made of the branch of the lead of the team: the coordinator integrates the
//! members' branches into its own and gets the gate green on it, and a solo agent's pull request is made of the branch of
//! its item. The daemon publishes that branch when the lead's last gate result passes on a clean tree at its tip. In the
//! per-item mode (a team of several members whose repository says `publication = "per-item"`) every item is published
//! from its own branch by its holder's task, with the holder's gate, whatever the lead does. What is decided here is which
//! items go in which pull request, who publishes it, and the texts. Pushing and talking to GitHub is the owner's
//! (`owner/rounds.rs`).

use agent_core::config::{PublicationMode, RepoName};
use agent_core::ids::{AgentName, BranchName, InvalidBranchName, InvalidName, ItemId, TaskId};
use agent_core::kinds::Role;
use agent_core::prompt::{AutopilotPrompt, Variables, VariablesError};
use agent_core::state::{
    GateRecord, ItemPhase, ItemProgress, Member, PrNumber, PullRequest, Rejection, ReviewOutcome, Round, Run, RunEnd,
    RunState, Team, Timestamp,
};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_core::task_list::Item;
use agent_runtime::autopilot_prompts::{AutopilotPrompts, RenderAutopilotTextError};

use super::team::{agent_name, task_branch};

/// The longest title of a pull request the harness writes, in characters: GitHub's limit is 256.
pub(super) const MAX_TITLE_CHARS: usize = 200;

/// An item that joins a pull request: finished by its member, to be checked against the branch of the pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Joining {
    /// The item.
    pub(super) item: ItemId,
    /// The branch its member worked on it on; it is part of the pull request when the head contains it.
    pub(super) branch: BranchName,
}

/// What is published of a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Publish {
    /// A pull request is opened for these items, none of which has one.
    Open {
        /// The items that go in it.
        items: Vec<Joining>,
    },
    /// The pull request is updated: its items were fixed, and these finished items join it.
    Update {
        /// The pull request.
        pr: PullRequest,
        /// The items of the pull request that are being fixed.
        fixing: Vec<ItemId>,
        /// The finished items that join it.
        joining: Vec<Joining>,
    },
}

/// A branch that is to be published, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Publication {
    /// The branch the pull request is made of.
    pub(super) head_branch: BranchName,
    /// The task whose worktree has the head branch out, whose gate record publishes it and who is sent back.
    pub(super) publisher: TaskId,
    /// What is done to the pull request.
    pub(super) publish: Publish,
}

/// Why the publications of a team cannot be decided.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PlanError {
    /// The name of the lead is not an agent name.
    #[error("the name of the lead of the team is not an agent name")]
    Name(#[from] InvalidName),
    /// The branch of the lead is not a branch name.
    #[error("the branch of the lead of the team is not a branch name")]
    Branch(#[from] InvalidBranchName),
}

/// The team (integration) branch of `team`: the branch of its lead's task. `None` for a solo task, whose items keep
/// their own branches, and for a team without a lead.
///
/// # Errors
/// [`PlanError`] when the lead's name or branch is not valid.
pub(super) fn team_branch(team: &Team) -> Result<Option<BranchName>, PlanError> {
    let roster = team.crew().roster();
    match roster.first() {
        Some((role, lead)) => lead_branch(*role, lead),
        None => Ok(None),
    }
}

/// The team branch led by `lead` in `role`; see [`team_branch`].
fn lead_branch(role: Role, lead: &Member) -> Result<Option<BranchName>, PlanError> {
    match role {
        Role::Solo => Ok(None),
        Role::Coordinator | Role::Member | Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => {
            // A lead's own branch is named after the agent its task was first given to, whoever holds it now.
            Ok(Some(task_branch(&agent_name(lead.bus_agent())?, lead.task())?))
        }
    }
}

/// The branches of `team` that are ready to be published.
///
/// In the integration mode the lead has finished (its task waits) and has something to publish, and the lead publishes
/// every branch. In the per-item mode (see [`plan_per_item`]) each item is looked at on its own, the lead need not wait,
/// and the holder of an item publishes it. The rules below are those of the integration mode.
///
/// - A finished item (its member waits, or its member is stopped or gone and the lead ended with `STATUS: DONE`) with
///   no pull request opens one. A branch has one pull request at a time: while
///   an item of the team is in review or approved on it, the finished items wait, except that a team's items that the
///   head of an update contains join it.
/// - An item that is being fixed, when its lead waits, updates its pull request.
///
/// # Errors
/// [`PlanError`] when a name of the team is not valid.
pub(super) fn plan_publications(team: &Team) -> Result<Vec<Publication>, PlanError> {
    let roster = team.crew().roster();
    let Some((role, lead)) = roster.first() else {
        return Ok(Vec::new());
    };
    if is_per_item(team, *role) {
        return Ok(plan_per_item(team, &roster));
    }
    // The lead that works may still change its branch: what it has done is published when it is done.
    if lead.status() != TaskStatus::Waiting {
        return Ok(Vec::new());
    }
    let current = |assignee: &AgentName| current_pull(team, assignee);
    // A member's earlier delivery cannot publish a new fix before that fix run finishes.
    if team.items().iter().any(|item| {
        let ItemPhase::Fixing { assignee, branch, pr } = item.phase() else {
            return false;
        };
        if current(assignee) != Some(pr.number) || assignee.as_str() == lead.agent().name() || branch == &pr.branch {
            return false;
        }
        let holder = roster
            .iter()
            .find(|(_, member)| member.agent().name() == assignee.as_str());
        !holder.is_some_and(|(_, member)| {
            member.status() == TaskStatus::Waiting
                && holder_reported_done(team, item, member)
                && member.runs().last().is_some_and(|run| {
                    item.fix_passes().last().is_some_and(|pass| {
                        pass.requested_by
                            .iter()
                            .all(|review| review.requested_at <= run.started_at())
                    })
                })
        })
    }) {
        return Ok(Vec::new());
    }
    let team_branch = lead_branch(*role, lead)?;
    let mut groups: Vec<Group> = Vec::new();
    for progress in team.items() {
        // A fix handover does not finish the same assignee's unrelated work in progress.
        if let ItemPhase::InProgress { assignee, .. } = progress.phase()
            && current(assignee).is_some()
        {
            continue;
        }
        if let ItemPhase::Fixing { assignee, pr, .. } = progress.phase()
            && current(assignee) != Some(pr.number)
        {
            continue;
        }
        // An accepted delivery waits for the merge of another PR, also when a stop of the team abandoned its round.
        if team.delivery_waits().any(|round| round.item() == Some(progress.id()))
            || team
                .round_of(progress.id())
                .is_some_and(|round| round.delivery_closed_at().is_some())
        {
            continue;
        }
        match progress.phase() {
            ItemPhase::InProgress { assignee, branch } if joins(&roster, assignee.as_str(), lead) => {
                let head = match (team_branch.as_ref(), team.round_of(progress.id())) {
                    (Some(integration), Some(round)) if returned_delivery(team, progress.id()) => {
                        format!("{integration}-{}-{}", progress.id(), round.id()).parse()?
                    }
                    (Some(integration), round) => match round.and_then(agent_core::state::Round::part) {
                        Some(key) => format!("{integration}-{}{key}", progress.id()).parse()?,
                        None if assignee.as_str() == lead.agent().name() => branch.clone(),
                        None => integration.clone(),
                    },
                    (None, Some(_) | None) => branch.clone(),
                };
                with_group(&mut groups, &head, lead.task(), |group| {
                    group.joining.push(Joining {
                        item: progress.id(),
                        branch: branch.clone(),
                    });
                });
            }
            ItemPhase::Fixing { pr, .. } => with_group(&mut groups, &pr.branch, lead.task(), |group| {
                group.fixing.push(progress.id());
                group.pr.get_or_insert_with(|| pr.clone());
            }),
            ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => {
                with_group(&mut groups, &pr.branch, lead.task(), |group| group.occupied = true);
            }
            ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => {}
        }
    }
    Ok(groups.into_iter().filter_map(Group::publication).collect())
}

/// Whether `team` publishes each of its items on its own: a team of several members in the per-item mode. A solo task is
/// published as before, whatever the mode of its repository.
fn is_per_item(team: &Team, role: Role) -> bool {
    team.publication() == PublicationMode::PerItem && !matches!(role, Role::Solo)
}

/// The number of the pull request of the fix that `assignee` is selected for, if there is one.
fn current_pull(team: &Team, assignee: &AgentName) -> Option<PrNumber> {
    agent_core::decide::fix::current_fix(team, assignee.as_str())
        .and_then(|id| team.item(id))
        .and_then(super::merge::pull_of)
}

/// The publications of a per-item team: an item is looked at on its own and is published from its holder's own branch,
/// by the holder's task, whatever the other items and the lead do. No pull request takes another item, so `joining` is
/// always empty.
///
/// - An item in progress whose holder has finished opens a pull request of its branch: the holder's task waits and its
///   last run reported `STATUS: DONE`, or the holder is stopped and the lead reported `STATUS: DONE`. A holder that is no
///   longer in the crew has no worktree: the lead, when it reported `STATUS: DONE`, publishes the item's branch.
/// - An item that is being fixed updates its own pull request when its holder waits after the fix run.
fn plan_per_item(team: &Team, roster: &[(Role, &Member)]) -> Vec<Publication> {
    let lead = roster.first().map(|(_, lead)| *lead);
    let mut plan = Vec::new();
    for progress in team.items() {
        if held_back(team, progress) {
            continue;
        }
        match progress.phase() {
            ItemPhase::InProgress { assignee, branch } => {
                let Some(holder) = holder_of(roster, assignee) else {
                    // No task of the crew has the item's branch out: the lead, when it ended DONE, publishes it.
                    if let Some(lead) = lead.filter(|lead| reported_done(lead)) {
                        plan.push(open_of(progress.id(), branch, lead));
                    }
                    continue;
                };
                let finished = match holder.status() {
                    TaskStatus::Waiting => holder_reported_done(team, progress, holder),
                    TaskStatus::Stopped => lead.is_some_and(reported_done),
                    TaskStatus::Queued
                    | TaskStatus::Running
                    | TaskStatus::Questions
                    | TaskStatus::Paused
                    | TaskStatus::Done
                    | TaskStatus::Failed => false,
                };
                if finished {
                    plan.push(open_of(progress.id(), branch, holder));
                }
            }
            ItemPhase::Fixing { assignee, pr, .. } => {
                let Some(holder) = holder_of(roster, assignee) else {
                    continue;
                };
                if holder.status() == TaskStatus::Waiting && fix_run_is_over(progress, holder) {
                    plan.push(Publication {
                        head_branch: pr.branch.clone(),
                        publisher: holder.task().clone(),
                        publish: Publish::Update {
                            pr: pr.clone(),
                            fixing: vec![progress.id()],
                            joining: Vec::new(),
                        },
                    });
                }
            }
            ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Pending | ItemPhase::Done { .. } => {}
        }
    }
    plan
}

/// The publication that opens the pull request of `item` on its own `branch`, published by the task of `publisher`.
fn open_of(item: ItemId, branch: &BranchName, publisher: &Member) -> Publication {
    Publication {
        head_branch: branch.clone(),
        publisher: publisher.task().clone(),
        publish: Publish::Open {
            items: vec![Joining {
                item,
                branch: branch.clone(),
            }],
        },
    }
}

/// Whether `progress` waits in the per-item planner: a fix handover does not finish the same assignee's unrelated work
/// in progress, and an accepted delivery waits for the merge of another pull request.
fn held_back(team: &Team, progress: &ItemProgress) -> bool {
    let fix_busy = match progress.phase() {
        ItemPhase::InProgress { assignee, .. } => current_pull(team, assignee).is_some(),
        ItemPhase::Fixing { assignee, pr, .. } => current_pull(team, assignee) != Some(pr.number),
        ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => false,
    };
    fix_busy
        || team.delivery_waits().any(|round| round.item() == Some(progress.id()))
        || team
            .round_of(progress.id())
            .is_some_and(|round| round.delivery_closed_at().is_some())
}

/// The member of `roster` whose agent is `assignee`, if it is in the crew.
fn holder_of<'m>(roster: &[(Role, &'m Member)], assignee: &AgentName) -> Option<&'m Member> {
    roster
        .iter()
        .find(|(_, member)| member.agent().name() == assignee.as_str())
        .map(|(_, member)| *member)
}

/// Whether the newest run that did not end SLEEPING reported DONE after the gate request or reviews asking for the fix.
/// A message-only sleeping run leaves the completed fix ready for publication.
fn fix_run_is_over(item: &ItemProgress, member: &Member) -> bool {
    let Some(run) = member.runs().iter().rfind(|run| {
        !matches!(
            run.state(),
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Sleeping
                },
                ..
            }
        )
    }) else {
        return false;
    };
    matches!(
        run.state(),
        RunState::Ended {
            end: RunEnd::Reported {
                outcome: RunOutcome::Done
            },
            ..
        }
    ) && if let Some(cause) = item.active_base_gate_fix() {
        cause.requested_at <= run.started_at()
    } else {
        item.fix_passes().last().is_some_and(|pass| {
            pass.requested_by
                .iter()
                .all(|review| review.requested_at <= run.started_at())
        })
    }
}

/// The task whose worktree publishes `pr` in `team`, if the team has one.
///
/// In integration mode every pull request is published from the lead's worktree. In the per-item mode it is the task
/// named in the head branch (`agents/<agent>/<task>` followed by `-<item>` or `-<part>`), when that task is in the crew;
/// a task whose id is only the start of the named one does not count.
pub(super) fn publisher_of_pr(team: &Team, pr: &PullRequest) -> Option<TaskId> {
    let roster = team.crew().roster();
    let (role, lead) = roster.first()?;
    if !is_per_item(team, *role) {
        return Some(lead.task().clone());
    }
    roster
        .iter()
        .map(|(_, member)| member.task())
        .filter(|task| agent_core::decide::assign::dispatch::names_task(&pr.branch, task))
        .max_by_key(|task| task.as_str().len())
        .cloned()
}

/// The task whose record holds the checks of the round `round` of `team` before the pull request is recorded in the state.
///
/// In the integration mode this is the lead's task, as for a pull request. In the per-item mode it is the task of the
/// holder of the round's item while the item is in progress or being fixed; a round without such a holder, or of an item
/// in another phase, has the lead's task.
pub(super) fn publisher_of_round(team: &Team, round: &Round) -> Option<TaskId> {
    let roster = team.crew().roster();
    let (role, lead) = roster.first()?;
    if !is_per_item(team, *role) {
        return Some(lead.task().clone());
    }
    let assignee = round
        .item()
        .and_then(|id| team.item(id))
        .and_then(|item| match item.phase() {
            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee),
            ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => {
                None
            }
        });
    let Some(assignee) = assignee else {
        return Some(lead.task().clone());
    };
    holder_of(&roster, assignee)
        .map(|member| member.task().clone())
        .or_else(|| Some(lead.task().clone()))
}

/// Whether an observed closed claim requires independent publication of this item's replacement round.
pub(super) fn returned_delivery(team: &Team, item: ItemId) -> bool {
    team.rounds()
        .iter()
        .any(|round| round.item() == Some(item) && round.delivery_closed_at().is_some())
}

/// Whether the pull request of `item` is made of a branch of its own that the harness creates at the lead's tip: the item
/// is a split part or a delivery that was returned. A per-item team has no such branch: its item branch, or the part
/// branch of the member, already exists and is the head.
pub(super) fn wants_part_head(team: &Team, item: ItemId) -> bool {
    team.publication() != PublicationMode::PerItem
        && (returned_delivery(team, item) || team.round_of(item).is_some_and(|round| round.part().is_some()))
}

/// What is known of one branch while the items are looked at.
struct Group {
    /// The branch.
    head: BranchName,
    /// The task that publishes the branch.
    publisher: TaskId,
    /// Whether an item of it is in review or approved: its pull request is open and not being fixed.
    occupied: bool,
    /// The items of its pull request that are being fixed.
    fixing: Vec<ItemId>,
    /// The pull request of the items being fixed.
    pr: Option<PullRequest>,
    /// The items that are finished and have no pull request.
    joining: Vec<Joining>,
}

impl Group {
    /// What is to be done to the branch, if anything.
    fn publication(self) -> Option<Publication> {
        let publish = match self.pr {
            Some(pr) => Publish::Update {
                pr,
                fixing: self.fixing,
                joining: self.joining,
            },
            None if !self.occupied && !self.joining.is_empty() => Publish::Open { items: self.joining },
            None => return None,
        };
        Some(Publication {
            head_branch: self.head,
            publisher: self.publisher,
            publish,
        })
    }
}

/// Changes the group of `head` in `groups` with `change`; the group is made first when there is none.
fn with_group(groups: &mut Vec<Group>, head: &BranchName, publisher: &TaskId, change: impl FnOnce(&mut Group)) {
    if let Some(group) = groups.iter_mut().find(|group| group.head == *head) {
        change(group);
        return;
    }
    let mut group = Group {
        head: head.clone(),
        publisher: publisher.clone(),
        occupied: false,
        fixing: Vec::new(),
        pr: None,
        joining: Vec::new(),
    };
    change(&mut group);
    groups.push(group);
}

/// Whether the item in progress with the member of the crew called `name` joins a publication of the branch of `lead`:
/// its member has finished (its task waits), or the member's task is stopped or no longer in the crew and the lead's
/// last run ended with `STATUS: DONE`. The item follows its task, not the agent that started it: a lead that delivered
/// the work of a member that is gone publishes it.
fn joins(roster: &[(Role, &Member)], name: &str, lead: &Member) -> bool {
    let holder = roster.iter().find(|(_, member)| member.agent().name() == name);
    match holder.map(|(_, member)| member.status()) {
        Some(TaskStatus::Waiting) => true,
        Some(TaskStatus::Stopped) | None => reported_done(lead),
        Some(
            TaskStatus::Queued
            | TaskStatus::Running
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Done
            | TaskStatus::Failed,
        ) => false,
    }
}

/// When `progress` was last sent back to its member: the later of its last fix pass's requests and its last rejection by
/// the lead. `None` when it was never sent back, so every run of its round counts.
pub(in crate::daemon) fn sent_back_at(progress: &ItemProgress) -> Option<Timestamp> {
    let fix_pass = progress
        .fix_passes()
        .last()
        .into_iter()
        .flat_map(|pass| &pass.requested_by)
        .map(|review| match review.outcome {
            ReviewOutcome::Submitted { at, .. } => at,
            ReviewOutcome::Pending => review.requested_at,
        });
    let returned = progress.rejections().and_then(<[Rejection]>::last).map(Rejection::at);
    fix_pass.chain(returned).max()
}

/// Whether the member that ran `runs` finished the item `progress` since the item was last sent back: the newest of its
/// runs in the item's round since then that did not end sleeping ended with `STATUS: DONE`. A wake-up run that only reads
/// a message and sleeps leaves the DONE standing; a run that failed, asked questions or gave no status does not.
pub(in crate::daemon) fn finished_since_sent_back(team: &Team, progress: &ItemProgress, runs: &[Run]) -> bool {
    let Some(round) = team.round_of(progress.id()) else {
        return false;
    };
    let sent_back = sent_back_at(progress);
    let newest = runs.iter().rfind(|run| {
        run.rounds().contains(round.id())
            && sent_back.is_none_or(|at| run.started_at() >= at)
            && !matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Sleeping
                    },
                    ..
                }
            )
    });
    newest.is_some_and(|run| {
        matches!(
            run.state(),
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Done
                },
                ..
            }
        )
    })
}

/// Whether the newest of `runs` begun at or after `since` that did not end sleeping ended with `STATUS: DONE`: a pass
/// given at `since` (a merge conflict pass) was finished, also when a wake-up run that only read a message and slept
/// followed it. A run that failed, asked questions or gave no status since then does not count as done.
pub(in crate::daemon) fn done_since(runs: &[Run], since: Timestamp) -> bool {
    let newest = runs.iter().rfind(|run| {
        run.started_at() >= since
            && !matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Sleeping
                    },
                    ..
                }
            )
    });
    newest.is_some_and(|run| {
        matches!(
            run.state(),
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Done
                },
                ..
            }
        )
    })
}

/// Whether `member`, the holder of `progress`, finished that item: when the item's round is open, its DONE since the
/// item was last sent back ([`finished_since_sent_back`]); otherwise its last run reported `STATUS: DONE`
/// ([`reported_done`]). Every caller has the item the member holds, so a member's other items do not decide the answer.
pub(in crate::daemon) fn holder_reported_done(team: &Team, progress: &ItemProgress, member: &Member) -> bool {
    match team.round_of(progress.id()) {
        Some(round) if round.is_open() => finished_since_sent_back(team, progress, member.runs()),
        Some(_) | None => reported_done(member),
    }
}

/// Whether the last run of `member` ended with `STATUS: DONE`.
pub(super) fn reported_done(member: &Member) -> bool {
    member.runs().last().is_some_and(|run| {
        matches!(
            run.state(),
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Done
                },
                ..
            }
        )
    })
}

/// The title and the description of a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PullText {
    /// The title, on one line.
    pub(super) title: String,
    /// The description.
    pub(super) body: String,
}

/// Why the text of a pull request cannot be made.
#[derive(Debug, thiserror::Error)]
pub(super) enum PullTextError {
    /// There is no item to write about.
    #[error("a pull request is written for at least one item")]
    NoItems,
    /// An item is not in the task list: a mistake of the daemon.
    #[error("item {item} is not in the task list")]
    NoSuchItem {
        /// The item.
        item: ItemId,
    },
    /// A variable name of the program is not valid.
    #[error("a variable of a text is not valid")]
    Variable(#[from] VariablesError),
    /// A text does not take the values it is given.
    #[error("cannot render a text of the pull request")]
    Render(#[from] RenderAutopilotTextError),
}

/// The title and the description of the pull request of `items` of `team`, after the gate said `gate`.
///
/// # Errors
/// [`PullTextError`].
pub(super) fn pull_text(
    texts: &AutopilotPrompts,
    team: &Team,
    repo: &RepoName,
    items: &[ItemId],
    gate: &GateRecord,
) -> Result<PullText, PullTextError> {
    if items.is_empty() {
        return Err(PullTextError::NoItems);
    }
    let list = team.task_list().list();
    let listed = items
        .iter()
        .map(|id| list.item(*id).ok_or(PullTextError::NoSuchItem { item: *id }))
        .collect::<Result<Vec<&Item>, _>>()?;
    let ids: Vec<String> = listed.iter().map(|item| item.id.to_string()).collect();
    let titles: Vec<&str> = listed.iter().map(|item| item.title.as_str()).collect();
    let title = texts.render(
        AutopilotPrompt::PrTitle,
        &Variables::new()
            .with("item_ids", ids.join(", "))?
            .with("item_titles", titles.join("; "))?,
    )?;
    let sections = listed
        .iter()
        .map(|item| item_section(texts, item))
        .collect::<Result<Vec<String>, _>>()?;
    let mut body = texts.render(
        AutopilotPrompt::PrBody,
        &Variables::new()
            .with("team", team.id().as_str())?
            .with("repo", repo.as_str())?
            .with("gate", gate.summary())?
            .with("items", sections.join(SECTION_SEPARATOR))?,
    )?;
    for id in items {
        if let Some(key) = team.round_of(*id).and_then(agent_core::state::Round::part)
            && let Some(plan) = team.splits().iter().find(|plan| plan.parent() == *id)
            && let Some((_, context)) = crate::split_context::lines(plan, team.rounds(), team.part_assignments())
                .into_iter()
                .find(|(part, _)| *part == key)
        {
            body.push_str(SECTION_SEPARATOR);
            body.push_str(&texts.render(AutopilotPrompt::PrSplit, &Variables::new().with("split", context)?)?);
        }
    }
    if let Some(base) = team.unpushed_base() {
        body.push_str(SECTION_SEPARATOR);
        body.push_str(
            &texts.render(
                AutopilotPrompt::PrUnpushedBase,
                &Variables::new()
                    .with("base", base.branch.as_str())?
                    .with("count", base.count.to_string())?
                    .with("first", format!("{:.7}", base.first.as_str()))?
                    .with("subject", &base.subject)?,
            )?,
        );
    }
    Ok(PullText {
        title: title.trim().chars().take(MAX_TITLE_CHARS).collect(),
        body: body.trim_end().to_owned(),
    })
}

/// Between two sections of a description: a blank line.
const SECTION_SEPARATOR: &str = "\n\n";

/// One item in a description: the item, then its expected result and its checks, those it has.
fn item_section(texts: &AutopilotPrompts, item: &Item) -> Result<String, PullTextError> {
    let values = Variables::new()
        .with("item_id", item.id.to_string())?
        .with("item_title", &item.title)?
        .with("item_description", &item.description)?;
    let mut sections = vec![texts.render(AutopilotPrompt::PrBodyItem, &values)?];
    if let Some(expected) = &item.expected_result {
        let values = Variables::new().with("expected", expected)?;
        sections.push(texts.render(AutopilotPrompt::PrBodyExpected, &values)?);
    }
    if let Some(checks) = &item.checks {
        let values = Variables::new().with("checks", checks)?;
        sections.push(texts.render(AutopilotPrompt::PrBodyChecks, &values)?);
    }
    Ok(sections
        .iter()
        .map(|section| section.trim_end())
        .collect::<Vec<_>>()
        .join(SECTION_SEPARATOR))
}

#[cfg(test)]
mod per_item_tests;
#[cfg(test)]
mod tests;

pub(super) mod description;
