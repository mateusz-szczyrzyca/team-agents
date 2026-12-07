//! Work assignment: which task-list item goes to which member next.
//!
//! The rules, as `docs/architecture.md` states them:
//!
//! - The daemon gives one item to each member at a time. A member is busy while it is the assignee of an item that
//!   is in progress or being fixed; an item in review no longer holds its member.
//! - The items of a feature are taken in the order written: the next starts when every earlier one is merged — with
//!   `--no-merge`, when it is approved by both reviews.
//! - Features run in parallel once the features they depend on are merged: all their items are done. A dependency
//!   is released by a merge only, `--no-merge` or not: an approved item has not reached the base branch the
//!   dependent feature builds on.
//! - Workers take no items: they serve `delegate` requests, the first free one in the configured order
//!   ([`first_free_worker`]).

pub mod dispatch;
pub mod tier;

use std::collections::HashSet;

use crate::ids::{AgentName, ItemId};
use crate::state::{ItemPhase, ItemProgress, MergeMode};
use crate::task_list::{Feature, TaskList};

/// What [`next_assignments`] decides from.
#[derive(Debug, Clone, Copy)]
pub struct AssignmentRequest<'a> {
    /// The team's task list.
    pub list: &'a TaskList,
    /// The progress of every item of the list, as the team's state keeps it.
    pub progress: &'a [ItemProgress],
    /// What happens to an approved pull request: it decides when the next item of a feature may start.
    pub merge: MergeMode,
    /// The members that may take an item now, in the order they are offered one: not paused, stopped or asking. A
    /// member that is busy with an item is left out by [`next_assignments`] itself.
    pub available: &'a [AgentName],
}

/// An item given to a member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    /// The item that starts.
    pub item: ItemId,
    /// The member that works on it.
    pub member: AgentName,
}

/// Why no assignment can be decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AssignError {
    /// The progress has no entry for an item of the list; the state keeps one for every item, so this is a state that
    /// does not belong to the list.
    #[error("the progress has no entry for item {item} of the task list")]
    MissingProgress {
        /// The item without progress.
        item: ItemId,
    },
}

/// The items that start now and the members that take them.
///
/// Items that may start are offered to the free members in the order of `request.available`; the item of the
/// feature written first goes to the first free member. Items and members left over wait for the next call.
///
/// # Errors
/// [`AssignError::MissingProgress`] when an item of the list has no progress.
pub fn next_assignments(request: &AssignmentRequest<'_>) -> Result<Vec<Assignment>, AssignError> {
    let items = ItemSets::of(request.progress);
    if let Some(item) = request.list.items().find(|item| !items.known.contains(&item.id)) {
        return Err(AssignError::MissingProgress { item: item.id });
    }
    let features = request.list.features();
    let starting = features
        .iter()
        .filter(|feature| dependencies_merged(feature, features, &items))
        .filter_map(|feature| next_item(feature, &items, request.merge));
    let mut offered = HashSet::new();
    let free = request
        .available
        .iter()
        .filter(|member| !items.busy.contains(*member) && offered.insert(*member));
    Ok(starting
        .zip(free)
        .map(|(item, member)| Assignment {
            item,
            member: member.clone(),
        })
        .collect())
}

/// What the progress of the items says, by item, for the questions [`next_assignments`] asks.
struct ItemSets<'a> {
    /// Every item that has a progress.
    known: HashSet<ItemId>,
    /// The items not started.
    pending: HashSet<ItemId>,
    /// The items approved by their reviews and not merged.
    approved: HashSet<ItemId>,
    /// The items that are done: merged, or listed as done.
    done: HashSet<ItemId>,
    /// The members that are the assignee of an item in progress or being fixed.
    busy: HashSet<&'a AgentName>,
}

impl<'a> ItemSets<'a> {
    /// Sorts the items of `progress` by where they are.
    fn of(progress: &'a [ItemProgress]) -> Self {
        let mut sets = Self {
            known: HashSet::new(),
            pending: HashSet::new(),
            approved: HashSet::new(),
            done: HashSet::new(),
            busy: HashSet::new(),
        };
        for item in progress {
            let id = item.id();
            sets.known.insert(id);
            let set = match item.phase() {
                ItemPhase::Pending => &mut sets.pending,
                ItemPhase::Approved { .. } => &mut sets.approved,
                ItemPhase::Done { .. } => &mut sets.done,
                ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => {
                    sets.busy.insert(assignee);
                    continue;
                }
                ItemPhase::InReview { .. } => continue,
            };
            set.insert(id);
        }
        sets
    }

    /// Whether the item no longer holds back the next one of its feature: merged, or with `--no-merge` approved.
    fn is_settled(&self, item: ItemId, merge: MergeMode) -> bool {
        self.done.contains(&item) || (merge == MergeMode::NoMerge && self.approved.contains(&item))
    }
}

/// Whether every feature `feature` depends on is merged: all its items are done.
fn dependencies_merged(feature: &Feature, features: &[Feature], items: &ItemSets<'_>) -> bool {
    features
        .iter()
        .filter(|other| feature.depends_on.contains(&other.number))
        .all(|dependency| dependency.items.iter().all(|item| items.done.contains(&item.id)))
}

/// The item of `feature` that starts next: the first that is not settled, if it is not started yet.
fn next_item(feature: &Feature, items: &ItemSets<'_>, merge: MergeMode) -> Option<ItemId> {
    let first = feature.items.iter().find(|item| !items.is_settled(item.id, merge))?;
    items.pending.contains(&first.id).then_some(first.id)
}

/// The worker that serves the next `delegate` request: the first of `workers`, in their configured order, that is
/// not in `busy`.
#[must_use]
pub fn first_free_worker<'a>(workers: &'a [AgentName], busy: &[AgentName]) -> Option<&'a AgentName> {
    workers.iter().find(|worker| !busy.contains(worker))
}

/// Whether the agent named `name` holds a crew or reviewer task that is not Done, Stopped or Failed in a team that is
/// not finished, other than the team `asked_about`.
#[must_use]
pub fn holds_unfinished_crew_task_in_other_team(
    state: &crate::state::State,
    name: &str,
    asked_about: &crate::ids::TeamId,
) -> bool {
    use crate::state::ItemPhase;

    state.teams().iter().any(|team| {
        // Skip the team asking the question.
        if team.id() == asked_about {
            return false;
        }
        // A team whose every item is settled is finished: what its crew still holds there is no reason to keep an
        // agent from another team. An item is settled when it is done, or approved in a team that does not merge: that
        // pull request is the human's now and the team does no more work on it. A team without items is one piece of
        // work for its lead, so it is not finished here.
        let merge = team.merge();
        if !team.items().is_empty()
            && team.items().iter().all(|progress| match progress.phase() {
                ItemPhase::Done { .. } => true,
                ItemPhase::Approved { .. } => merge == MergeMode::NoMerge,
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. } => false,
            })
        {
            return false;
        }
        // A crew task not done, stopped or failed holds its agent: the team counts on it until the team is finished.
        let crew_holds = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .filter(|member| member.agent().name() == name)
            .any(|member| !settled(member.status()));
        // A reviewer task holds its investigator only while it has work: a reviewer task kept `Waiting` after its review,
        // to be reused for the next pass, is no commitment, and holding it would lock the investigator out of every other
        // team until this one finishes (#653).
        let review_holds = team
            .reviewers()
            .iter()
            .filter(|member| member.agent().name() == name)
            .any(|member| match member.status() {
                crate::status::TaskStatus::Waiting => {
                    member.current_run().is_some() || crate::decide::investigator::has_pending_review(team, member)
                }
                status => !settled(status),
            });
        crew_holds || review_holds
    })
}

/// Whether a task in `status` is finished for good: done, stopped or failed.
const fn settled(status: crate::status::TaskStatus) -> bool {
    matches!(
        status,
        crate::status::TaskStatus::Done | crate::status::TaskStatus::Stopped | crate::status::TaskStatus::Failed
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// A feature after the other: 1 has three items, 2 depends on 1, 3 depends on nothing, 4 on 2 and 3.
    const LIST: &str = "\
Brief.

1. First
[ ] 1.1 One
[ ] 1.2 Two
[ ] 1.3 Three

2. Second
Depends on: 1
[ ] 2.1 Four
[ ] 2.2 Five

3. Third
Depends on: none
[ ] 3.1 Six

4. Fourth
Depends on: 2, 3
[ ] 4.1 Seven
";

    /// Two independent features, to be worked in parallel.
    const PARALLEL: &str = "\
Brief.

1. First
[ ] 1.1 One
[ ] 1.2 Two

2. Second
[ ] 2.1 Three
[ ] 2.2 Four

3. Third
[ ] 3.1 Five
";

    /// The item `id` as the list of `text` marks it: the progress of every item at the start of a team.
    fn fresh(list: &TaskList) -> Vec<ItemProgress> {
        list.items().map(|item| ItemProgress::new(item.id, item.mark)).collect()
    }

    fn name(text: &str) -> AgentName {
        text.parse().unwrap()
    }

    fn id(text: &str) -> ItemId {
        text.parse().unwrap()
    }

    fn names(texts: &[&str]) -> Vec<AgentName> {
        texts.iter().map(|text| name(text)).collect()
    }

    /// The progress of item `item` in `phase`, which is the JSON of the phase.
    fn progress(item: &str, phase: Value) -> ItemProgress {
        let mut value = json!({"id": item});
        value["phase"] = phase;
        serde_json::from_value(value).unwrap()
    }

    fn pull_request() -> Value {
        json!({"number": 7, "branch": "agents/codex-1/item", "opened_at": "2026-11-11T19:40:00Z"})
    }

    fn review(verdict: &str) -> Value {
        json!({
            "reviewer": "inv-opus",
            "task": "task-20261111-193007-k3x9",
            "requested_at": "2026-11-11T19:41:00Z",
            "outcome": {"status": "submitted", "verdict": verdict, "at": "2026-11-11T19:50:00Z"}
        })
    }

    fn in_progress(item: &str, assignee: &str) -> ItemProgress {
        progress(
            item,
            json!({"phase": "in_progress", "assignee": assignee, "branch": "agents/x/item"}),
        )
    }

    fn in_review(item: &str) -> ItemProgress {
        progress(item, json!({"phase": "in_review", "pr": pull_request(), "reviews": []}))
    }

    fn approved(item: &str) -> ItemProgress {
        progress(
            item,
            json!({"phase": "approved", "pr": pull_request(), "reviews": [review("APPROVE")]}),
        )
    }

    fn merged(item: &str) -> ItemProgress {
        progress(
            item,
            json!({"phase": "done", "completion": {
                "how": "merged", "pr": pull_request(), "at": "2026-11-11T20:00:00Z"
            }}),
        )
    }

    fn fixing(item: &str, assignee: &str) -> ItemProgress {
        serde_json::from_value(json!({
            "id": item,
            "phase": {"phase": "fixing", "assignee": assignee, "branch": "agents/x/item", "pr": pull_request()},
            "fix_passes": [{"requested_by": [review("REQUEST_CHANGES")]}]
        }))
        .unwrap()
    }

    /// Replaces the progress of the item numbered like `new` in `all`.
    fn with(mut all: Vec<ItemProgress>, new: ItemProgress) -> Vec<ItemProgress> {
        let slot = all.iter_mut().find(|p| p.id() == new.id()).unwrap();
        *slot = new;
        all
    }

    /// The assignments of `text` for `progress`, `available` members and `merge`.
    fn decide(
        text: &str,
        progress: &[ItemProgress],
        merge: MergeMode,
        available: &[&str],
    ) -> Result<Vec<Assignment>, AssignError> {
        let list = TaskList::parse(text).unwrap();
        let available = names(available);
        next_assignments(&AssignmentRequest {
            list: &list,
            progress,
            merge,
            available: &available,
        })
    }

    /// The assignments as `(item, member)` pairs of text.
    fn pairs(result: Result<Vec<Assignment>, AssignError>) -> Vec<(String, String)> {
        result
            .unwrap()
            .into_iter()
            .map(|a| (a.item.to_string(), a.member.to_string()))
            .collect()
    }

    fn pair(item: &str, member: &str) -> (String, String) {
        (item.to_owned(), member.to_owned())
    }

    fn start(text: &str) -> Vec<ItemProgress> {
        fresh(&TaskList::parse(text).unwrap())
    }

    // Rule: the first item of the first feature goes to the first available member.
    #[test]
    fn the_first_item_goes_to_the_first_member() {
        let all = start(PARALLEL);
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["codex-1"])),
            vec![pair("1.1", "codex-1")]
        );
    }

    // Rule: one item to each member at a time; features run in parallel, in the order written, and the feature
    // written last waits when there are fewer members than features.
    #[test]
    fn independent_features_go_to_different_members_in_the_order_written() {
        let all = start(PARALLEL);
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("1.1", "codex-1"), pair("2.1", "claude-1")]
        );
    }

    // Rule: more members than items that may start: the others get nothing.
    #[test]
    fn members_beyond_the_items_get_nothing() {
        let all = start(LIST);
        // Only features 1 and 3 may start: 2 waits for 1 and 4 for 2 and 3.
        assert_eq!(
            pairs(decide(LIST, &all, MergeMode::Autopilot, &["a", "b", "c", "d"])),
            vec![pair("1.1", "a"), pair("3.1", "b")]
        );
    }

    // Rule: the items of a feature are taken in order: while 1.1 is in progress, 1.2 does not start.
    #[test]
    fn a_feature_gives_one_item_at_a_time() {
        let all = with(start(PARALLEL), in_progress("1.1", "codex-1"));
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["claude-1", "gemini-1"])),
            vec![pair("2.1", "claude-1"), pair("3.1", "gemini-1")]
        );
    }

    // Rule: an item in review, being fixed or approved holds back the next one of its feature (autopilot).
    #[test]
    fn the_next_item_waits_while_the_previous_is_in_review_fixed_or_approved() {
        for previous in [in_review("1.1"), fixing("1.1", "codex-1"), approved("1.1")] {
            let all = with(start(PARALLEL), previous);
            assert_eq!(
                pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["claude-1"])),
                vec![pair("2.1", "claude-1")]
            );
        }
    }

    // Rule: the next item of a feature starts when the previous one is merged.
    #[test]
    fn the_next_item_starts_when_the_previous_is_merged() {
        let all = with(start(PARALLEL), merged("1.1"));
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["claude-1"])),
            vec![pair("1.2", "claude-1")]
        );
    }

    // Rule: with --no-merge the next item starts when the previous one is approved by both reviews.
    #[test]
    fn with_no_merge_the_next_item_starts_when_the_previous_is_approved() {
        let all = with(start(PARALLEL), approved("1.1"));
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::NoMerge, &["claude-1"])),
            vec![pair("1.2", "claude-1")]
        );
    }

    // Rule: with --no-merge an item in review is not approved yet: the next one still waits.
    #[test]
    fn with_no_merge_an_item_in_review_still_holds_the_next() {
        for previous in [
            in_review("1.1"),
            fixing("1.1", "codex-1"),
            in_progress("1.1", "codex-1"),
        ] {
            let all = with(start(PARALLEL), previous);
            assert_eq!(
                pairs(decide(PARALLEL, &all, MergeMode::NoMerge, &["claude-1"])),
                vec![pair("2.1", "claude-1")]
            );
        }
    }

    // Rule: items the list marks done are skipped; the next open item of the feature starts.
    #[test]
    fn items_marked_done_in_the_list_are_skipped() {
        let text = "Brief.\n\n1. First\n[x] 1.1 One\n[ ] 1.2 Two\n[x] 1.3 Three\n[ ] 1.4 Four\n";
        let all = start(text);
        assert_eq!(
            pairs(decide(text, &all, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("1.2", "codex-1")]
        );
        let after = with(all, merged("1.2"));
        assert_eq!(
            pairs(decide(text, &after, MergeMode::Autopilot, &["codex-1"])),
            vec![pair("1.4", "codex-1")]
        );
    }

    // Rule: a feature whose items are all done starts nothing.
    #[test]
    fn a_finished_list_assigns_nothing() {
        let all = vec![
            merged("1.1"),
            merged("1.2"),
            merged("1.3"),
            merged("2.1"),
            merged("2.2"),
            merged("3.1"),
            merged("4.1"),
        ];
        assert_eq!(pairs(decide(LIST, &all, MergeMode::Autopilot, &["codex-1"])), vec![]);
    }

    // Rule: a feature starts when the features it depends on are merged: all their items done.
    #[test]
    fn a_feature_waits_for_the_features_it_depends_on() {
        let one_left = vec![
            merged("1.1"),
            merged("1.2"),
            progress("1.3", json!({"phase": "pending"})),
            ItemProgress::new(id("2.1"), crate::task_list::ItemMark::Open),
            ItemProgress::new(id("2.2"), crate::task_list::ItemMark::Open),
            merged("3.1"),
            ItemProgress::new(id("4.1"), crate::task_list::ItemMark::Open),
        ];
        assert_eq!(
            pairs(decide(LIST, &one_left, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("1.3", "codex-1")]
        );
        let done = with(one_left, merged("1.3"));
        assert_eq!(
            pairs(decide(LIST, &done, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("2.1", "codex-1")]
        );
    }

    // Rule: a feature that depends on two waits for both.
    #[test]
    fn a_feature_with_two_dependencies_waits_for_both() {
        let mut all = start(LIST);
        for done in ["1.1", "1.2", "1.3", "2.1", "2.2"] {
            all = with(all, merged(done));
        }
        // Feature 3 is not merged yet: 4 waits, and 3.1 is the one to start.
        assert_eq!(
            pairs(decide(LIST, &all, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("3.1", "codex-1")]
        );
        let all = with(all, merged("3.1"));
        assert_eq!(
            pairs(decide(LIST, &all, MergeMode::Autopilot, &["codex-1"])),
            vec![pair("4.1", "codex-1")]
        );
    }

    // Rule: a dependency is released by a merge only: with --no-merge an approved item does not release the features
    // that depend on its feature.
    #[test]
    fn an_approved_item_does_not_release_a_dependent_feature() {
        let mut all = start(LIST);
        for done in ["1.1", "1.2"] {
            all = with(all, merged(done));
        }
        let all = with(all, approved("1.3"));
        assert_eq!(
            pairs(decide(LIST, &all, MergeMode::NoMerge, &["codex-1", "claude-1"])),
            vec![pair("3.1", "codex-1")]
        );
    }

    // Rule: one item to each member at a time: a member busy with an item gets none.
    #[test]
    fn a_member_with_an_item_in_progress_is_busy() {
        let all = with(start(PARALLEL), in_progress("1.1", "codex-1"));
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("2.1", "claude-1")]
        );
    }

    // Rule: a member whose item is being fixed is busy as well.
    #[test]
    fn a_member_fixing_an_item_is_busy() {
        let all = with(start(PARALLEL), fixing("1.1", "codex-1"));
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["codex-1", "claude-1"])),
            vec![pair("2.1", "claude-1")]
        );
    }

    // Rule: an item in review no longer holds its member, who may take an item of another feature.
    #[test]
    fn a_member_whose_item_is_in_review_is_free() {
        let all = with(start(PARALLEL), in_review("1.1"));
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["codex-1"])),
            vec![pair("2.1", "codex-1")]
        );
    }

    // Rule: only the members offered take items: one that is paused or asking is left out by the caller.
    #[test]
    fn only_the_available_members_take_items() {
        let all = start(PARALLEL);
        assert_eq!(pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &[])), vec![]);
    }

    // Rule: a member named twice still gets one item.
    #[test]
    fn a_member_listed_twice_gets_one_item() {
        let all = start(PARALLEL);
        assert_eq!(
            pairs(decide(PARALLEL, &all, MergeMode::Autopilot, &["codex-1", "codex-1"])),
            vec![pair("1.1", "codex-1")]
        );
    }

    // Rule: a progress that lacks an item of the list is an error naming the item.
    #[test]
    fn a_missing_progress_is_refused() {
        let all = start(PARALLEL);
        let short = all.get(..all.len() - 1).unwrap().to_vec();
        assert_eq!(
            decide(PARALLEL, &short, MergeMode::Autopilot, &["codex-1"]),
            Err(AssignError::MissingProgress { item: id("3.1") })
        );
    }

    // Rule: workers take no items; a delegate request goes to the first free worker in the configured order.
    #[test]
    fn a_delegation_goes_to_the_first_free_worker_in_the_configured_order() {
        let workers = names(&["glm", "qwen", "kimi"]);
        assert_eq!(first_free_worker(&workers, &[]), Some(&name("glm")));
        assert_eq!(first_free_worker(&workers, &names(&["glm"])), Some(&name("qwen")));
        assert_eq!(
            first_free_worker(&workers, &names(&["qwen", "glm"])),
            Some(&name("kimi"))
        );
        assert_eq!(first_free_worker(&workers, &names(&["glm", "qwen", "kimi"])), None);
        assert_eq!(first_free_worker(&[], &[]), None);
    }

    // --- holds_unfinished_crew_task_in_other_team -----------------------------------------------

    use crate::state::fixtures::{at, inv, member, normal, task, team, team_id};
    use crate::state::{Crew, MergeMode, Participant, State, TaskListText, Team as StateTeam, TeamMembers};
    use crate::status::TaskStatus;

    /// A team with the given coordinator and member, at `team_id(1)`; it is finished when its items are done.
    fn team_with(coordinator: Participant, member_agent: Participant) -> StateTeam {
        let crew = Crew::team(TeamMembers {
            coordinator: member(11, coordinator),
            members: vec![member(12, member_agent)],
            workers: vec![],
        })
        .unwrap();
        StateTeam::new(
            team_id(1),
            "team-agents".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(crate::state::fixtures::LIST.to_owned()).unwrap(),
            crew,
        )
    }

    /// Moves the member of task `n` in `state` through `statuses`.
    fn go(state: &mut State, task_id: &crate::ids::TaskId, statuses: &[TaskStatus]) {
        let (_, mut found) = state.find_task_mut(task_id).unwrap();
        for status in statuses {
            found.transition(*status).unwrap();
        }
    }

    #[test]
    fn waiting_task_in_other_team_holds() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Waiting]);

        assert!(holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }

    #[test]
    fn questions_task_in_other_team_holds() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Questions]);

        assert!(holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }

    #[test]
    fn paused_task_in_other_team_holds() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Paused]);

        assert!(holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }

    #[test]
    fn done_task_in_other_team_does_not_hold() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Done]);

        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }

    #[test]
    fn stopped_task_in_other_team_does_not_hold() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Stopped]);

        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }

    #[test]
    fn failed_task_in_other_team_does_not_hold() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Failed]);

        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }

    #[test]
    fn waiting_task_in_finished_team_does_not_hold() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        // A team whose every item is done is finished, whoever of its crew still waits.
        let t = StateTeam::new(
            team_id(1),
            "team-agents".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new("Coordinator: inv-opus\n\nBuild the thing.\n\n1. First feature\n[x] 1.1 Done long ago\n    Nothing to do.\n".to_owned()).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(21, normal("codex-c")),
                members: vec![member(22, normal("codex-2"))],
                workers: vec![],
            })
            .unwrap(),
        );
        state.insert_team(t).unwrap();
        go(&mut state, &task(22), &[TaskStatus::Running, TaskStatus::Waiting]);

        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "codex-2",
            &team_id(0)
        ));
    }

    #[test]
    fn waiting_task_of_a_normal_agent_in_a_team_of_normal_agents_with_open_items_holds() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        let t = StateTeam::new(
            team_id(1),
            "team-agents".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(crate::state::fixtures::LIST.to_owned()).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(21, normal("codex-c")),
                members: vec![member(22, normal("codex-2"))],
                workers: vec![],
            })
            .unwrap(),
        );
        state.insert_team(t).unwrap();
        go(&mut state, &task(22), &[TaskStatus::Running, TaskStatus::Waiting]);

        assert!(holds_unfinished_crew_task_in_other_team(&state, "codex-2", &team_id(0)));
    }

    /// Team 1 of codex-c and codex-2 with one item, 1.1, approved by `inv-r1` (pull request 7), merged as `merge`.
    fn team_with_approved_item(merge: MergeMode) -> StateTeam {
        use crate::state::{PullRequest, Review, ReviewOutcome};
        use crate::status::ReviewVerdict;

        let mut t = StateTeam::new(
            team_id(1),
            "team-agents".parse().unwrap(),
            at(0),
            merge,
            TaskListText::new("Brief.\n\n1. First\n[ ] 1.1 One\n".to_owned()).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(21, normal("codex-c")),
                members: vec![member(22, normal("codex-2"))],
                workers: vec![],
            })
            .unwrap(),
        );
        let pr = PullRequest {
            number: crate::state::PrNumber::new(std::num::NonZeroU32::new(7).unwrap()),
            branch: "agents/codex-2/item".parse().unwrap(),
            opened_at: at(1),
        };
        let review = |outcome| Review {
            reviewer: "inv-r1".parse().unwrap(),
            task: task(23),
            requested_at: at(2),
            outcome,
        };
        let id: ItemId = "1.1".parse().unwrap();
        let mut item = t.item_mut(id).unwrap();
        item.advance(ItemPhase::InProgress {
            assignee: "codex-2".parse().unwrap(),
            branch: "agents/codex-2/item".parse().unwrap(),
        })
        .unwrap();
        item.advance(ItemPhase::InReview {
            pr: pr.clone(),
            reviews: vec![review(ReviewOutcome::Pending)],
        })
        .unwrap();
        item.submit_review(&task(23), ReviewVerdict::Approve, at(3)).unwrap();
        item.advance(ItemPhase::Approved {
            pr,
            reviews: vec![review(ReviewOutcome::Submitted {
                verdict: ReviewVerdict::Approve,
                at: at(3),
            })],
        })
        .unwrap();
        t
    }

    #[test]
    fn waiting_task_in_a_no_merge_team_whose_items_are_approved_does_not_hold() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with_approved_item(MergeMode::NoMerge)).unwrap();
        go(&mut state, &task(22), &[TaskStatus::Running, TaskStatus::Waiting]);

        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "codex-2",
            &team_id(0)
        ));
    }

    #[test]
    fn waiting_task_in_a_merging_team_whose_items_are_approved_holds() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state
            .insert_team(team_with_approved_item(MergeMode::Autopilot))
            .unwrap();
        go(&mut state, &task(22), &[TaskStatus::Running, TaskStatus::Waiting]);

        assert!(holds_unfinished_crew_task_in_other_team(&state, "codex-2", &team_id(0)));
    }

    /// Team 1 of codex-c and codex-2 whose item 1.1 is in review (pull request 7), with `inv-r1` as reviewer of task 23.
    /// The review of task 23 is still pending when `pending` is true; otherwise it was submitted and the item went back
    /// to the holder for fixes, so the reviewer task waits only to be reused for the next pass.
    fn team_with_reviewer(pending: bool) -> StateTeam {
        use crate::state::{PullRequest, Review, ReviewOutcome};
        use crate::status::ReviewVerdict;

        let mut t = StateTeam::new(
            team_id(1),
            "team-agents".parse().unwrap(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new("Brief.\n\n1. First\n[ ] 1.1 One\n".to_owned()).unwrap(),
            Crew::team(TeamMembers {
                coordinator: member(21, normal("codex-c")),
                members: vec![member(22, normal("codex-2"))],
                workers: vec![],
            })
            .unwrap(),
        );
        let pr = PullRequest {
            number: crate::state::PrNumber::new(std::num::NonZeroU32::new(7).unwrap()),
            branch: "agents/codex-2/item".parse().unwrap(),
            opened_at: at(1),
        };
        let id: ItemId = "1.1".parse().unwrap();
        let mut item = t.item_mut(id).unwrap();
        item.advance(ItemPhase::InProgress {
            assignee: "codex-2".parse().unwrap(),
            branch: "agents/codex-2/item".parse().unwrap(),
        })
        .unwrap();
        item.advance(ItemPhase::InReview {
            pr: pr.clone(),
            reviews: vec![Review {
                reviewer: "inv-r1".parse().unwrap(),
                task: task(23),
                requested_at: at(2),
                outcome: ReviewOutcome::Pending,
            }],
        })
        .unwrap();
        if !pending {
            item.submit_review(&task(23), ReviewVerdict::RequestChanges, at(3))
                .unwrap();
            item.advance(ItemPhase::Fixing {
                assignee: "codex-2".parse().unwrap(),
                branch: "agents/codex-2/item".parse().unwrap(),
                pr,
            })
            .unwrap();
        }
        t
    }

    /// `team_with_reviewer(pending)` with the reviewer task 23 of `inv-r1` added and moved to `Waiting`.
    fn state_with_waiting_reviewer(pending: bool) -> State {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with_reviewer(pending)).unwrap();
        state.add_reviewer(&team_id(1), member(23, inv("inv-r1"))).unwrap();
        go(&mut state, &task(23), &[TaskStatus::Running, TaskStatus::Waiting]);
        state
    }

    #[test]
    fn idle_reviewer_task_in_other_unfinished_team_does_not_hold() {
        let state = state_with_waiting_reviewer(false);

        // Team 1 still has work (its item is being fixed), but inv-r1 only keeps its finished reviewer task for reuse.
        assert!(!holds_unfinished_crew_task_in_other_team(&state, "inv-r1", &team_id(0)));
    }

    #[test]
    fn reviewer_task_with_a_pending_review_in_other_team_holds() {
        let state = state_with_waiting_reviewer(true);

        assert!(holds_unfinished_crew_task_in_other_team(&state, "inv-r1", &team_id(0)));
    }

    #[test]
    fn running_reviewer_task_in_other_team_holds() {
        let mut state = state_with_waiting_reviewer(false);
        go(&mut state, &task(23), &[TaskStatus::Queued, TaskStatus::Running]);

        assert!(holds_unfinished_crew_task_in_other_team(&state, "inv-r1", &team_id(0)));
    }

    // --- Takeover scenarios (used by choose_for) --------------------------------------------------

    #[test]
    fn investigator_waiting_as_coordinator_of_another_team_is_not_available_for_takeover() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Waiting]);

        // inv-b holds a Waiting crew task in unfinished team 1 → holds.
        assert!(holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
        // The coordinator (investigator inv-b, task 11) is also Waiting → holds.
        go(&mut state, &task(11), &[TaskStatus::Running, TaskStatus::Waiting]);
        assert!(holds_unfinished_crew_task_in_other_team(&state, "inv-b", &team_id(0)));
    }

    #[test]
    fn normal_agent_waiting_as_member_of_another_team_is_not_available_for_takeover() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state
            .insert_team(team_with(inv("inv-b"), normal("gemini-4-neon-medium")))
            .unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Waiting]);

        // A normal agent holding a Waiting crew task in another unfinished team holds.
        assert!(holds_unfinished_crew_task_in_other_team(
            &state,
            "gemini-4-neon-medium",
            &team_id(0)
        ));
    }

    #[test]
    fn free_agent_is_available_for_takeover() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();

        // An agent not in any other team does not hold.
        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-5",
            &team_id(0)
        ));
    }

    #[test]
    fn agent_whose_task_elsewhere_is_done_is_available_for_takeover() {
        let mut state = State::new();
        state.insert_team(team(0)).unwrap();
        state.insert_team(team_with(inv("inv-b"), normal("claude-2"))).unwrap();
        go(&mut state, &task(12), &[TaskStatus::Running, TaskStatus::Done]);

        // A normal agent with a Done task elsewhere does not hold.
        assert!(!holds_unfinished_crew_task_in_other_team(
            &state,
            "claude-2",
            &team_id(0)
        ));
    }
}
