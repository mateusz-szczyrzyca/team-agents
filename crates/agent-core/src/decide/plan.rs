//! The plan of a task at the end of its run: accept it, send the run back for it, or ask the human (`docs/plan.md`).
//!
//! A run of a role of `[plan] roles` that ends `STATUS: DONE` is sent back to the same agent when its task has no plan,
//! when the plan does not parse, when a step is still to do or in hand, or when a step the version before had is gone.
//! After `[plan] bounces` send-backs the human is asked once, in the task's questions file. Nothing happens for another
//! status, for a role outside the list, for a task created before plans, for a plan the human released, or when the
//! limit is `0`.
//!
//! The decision is pure: the daemon reads the plan and the state, calls [`decide_plan`] and acts on the verdict.

use std::num::NonZeroU32;

use crate::config::Plan as Policy;
use crate::ids::{AgentName, ItemId};
use crate::kinds::Role;
use crate::plan::{Plan, PlanError, Step, StepState};
use crate::state::split::PartKey;
use crate::state::{
    ItemPhase, LostTitle, PlanFault, PlanKeeping, PlanReason, PlanStage, RunEnd, SeededStep, StepMismatch,
};
use crate::status::RunOutcome;
use crate::task_list::requirements::RequirementId;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod requirement_tests;

#[cfg(test)]
#[path = "plan/worker/tests.rs"]
mod worker_tests;

/// What the daemon read at the end of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRead {
    /// The task wrote no plan.
    Missing,
    /// The text is not a plan: it does not parse, is not UTF-8 text, or is over the size limit.
    Unreadable {
        /// The line of the fault when the reader names one.
        line: Option<NonZeroU32>,
        /// What is wrong, in a line, as the reader says it.
        detail: String,
    },
    /// The plan, as the task wrote it.
    Parsed(Plan),
}

impl PlanRead {
    /// What the reader says of a text that is not a plan, with the line of the fault when it names one.
    #[must_use]
    pub fn unreadable(error: &PlanError) -> Self {
        Self::unreadable_with_detail(error, error.to_string())
    }

    /// What a correction prompt says of a parse error in `text`, quoting the line and explaining its cause.
    #[must_use]
    pub fn unreadable_in(error: &PlanError, text: &str) -> Self {
        Self::unreadable_with_detail(error, error.diagnostic(text))
    }

    /// Keeps the ordinary error and correction diagnostic on the same line-number conversion.
    fn unreadable_with_detail(error: &PlanError, detail: String) -> Self {
        let line = error
            .line()
            .and_then(|line| u32::try_from(line.get()).ok())
            .and_then(NonZeroU32::new);
        Self::Unreadable { line, detail }
    }

    /// The plan, when the text is one.
    #[must_use]
    pub fn plan(&self) -> Option<&Plan> {
        match self {
            Self::Parsed(plan) => Some(plan),
            Self::Missing | Self::Unreadable { .. } => None,
        }
    }
}

/// One round a run works for, as the plan keeping sees it: the item and the part of a split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanScope {
    /// The item the round works on; `None` for a round of a list without items.
    pub item: Option<ItemId>,
    /// The part of a split item the round works on; `None` for the whole item.
    pub part: Option<PartKey>,
}

/// Whether a run for the rounds `now` is the first run of another item than the runs for the rounds `before`, which
/// the task ran last. Only then does the task's plan keeping close, and its send-backs and release start again.
///
/// Both lists must be non-empty and share no [`PlanScope`]:
///
/// | before → now | result | case |
/// |---|---|---|
/// | `[1.1] → [1.2]` | true | a member's next item |
/// | `[4.1 part 1] → [4.1 part 2]` | true | the next part of a split |
/// | `[1.1] → [1.1]` | false | fix pass, send-back, run after an answer, new session, take-over, daemon restart |
/// | `[1.1] → [1.1, 7.1]` | false | a coordinator whose rounds grow |
/// | `[1.1, 2.1] → [2.1]` | false | rounds shrink |
/// | `[] → [1.1]` | false | first run, or a legacy run without rounds |
/// | `[1.1] → []` | false | a run without rounds |
/// | `[no item] → [no item]` | false | itemless list |
#[must_use]
pub fn another_item(before: &[PlanScope], now: &[PlanScope]) -> bool {
    !before.is_empty() && !now.is_empty() && !before.iter().any(|scope| now.contains(scope))
}

/// What the decision looks at: the run, the role of its task, the plan it read and what the task kept.
#[derive(Debug, Clone, Copy)]
pub struct PlanFacts<'a> {
    /// The role of the task whose run ended.
    pub role: Role,
    /// How the run ended.
    pub end: &'a RunEnd,
    /// What the daemon read at the end of the run.
    pub read: &'a PlanRead,
    /// The versions of the plan kept from earlier runs, oldest first; empty when none was.
    pub earlier: &'a [Plan],
    /// What the task keeps of its plan; `None` for a task created before plans.
    pub keeping: Option<&'a PlanKeeping>,
    /// The `[plan]` table of the configuration.
    pub policy: &'a Policy,
}

/// What the `DONE` of a run ends: the work the task's plan is about, or one turn of a coordinator whose members still
/// work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoneEnds {
    /// The work the task was given, as far as its plan goes: the plan is to say so.
    Work,
    /// A turn of a coordinator while items wait for a member or are with one: its plan has steps for them still.
    Turn,
}

/// What the `DONE` of a task of `role` ends, in a team whose items are in `phases`.
///
/// A solo agent and a member end their item with `DONE`. A coordinator also ends a turn with `DONE` after it integrated
/// one member's branch while others work (`prompts/harness/team/bus-member-finished.md`): its `DONE` ends the work only
/// when no item is pending or in progress — every item is in review, in a fix pass, approved or done.
#[must_use]
pub fn done_ends<'a>(role: Role, phases: impl IntoIterator<Item = &'a ItemPhase>) -> DoneEnds {
    done_ends_with(role, phases, |_| true)
}

/// What the `DONE` of a task of `role` ends, in a team whose items are in `phases`, when `works` says whether the member
/// an item in progress is with still works on it: an item whose member finished it and waits is the coordinator's to
/// integrate, not a member's work still to come. [`done_ends`] is this with every member still at work.
#[must_use]
pub fn done_ends_with<'a>(
    role: Role,
    phases: impl IntoIterator<Item = &'a ItemPhase>,
    works: impl Fn(&AgentName) -> bool,
) -> DoneEnds {
    match role {
        Role::Coordinator => {
            let mut phases = phases.into_iter();
            if phases.any(|phase| match phase {
                ItemPhase::Pending => true,
                ItemPhase::InProgress { assignee, .. } => works(assignee),
                ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => false,
            }) {
                DoneEnds::Turn
            } else {
                DoneEnds::Work
            }
        }
        Role::Solo | Role::Member | Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => {
            DoneEnds::Work
        }
    }
}

/// What happens after a run ended that reports done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanVerdict {
    /// The run ends as it says.
    Accept,
    /// The run goes back to the same agent with this reason.
    SendBack(PlanReason),
    /// The limit is reached: the human is asked about this reason.
    AskHuman(PlanReason),
}

/// Decides what happens to the plan of a task whose run ended as `end`, taking into account any step check mismatch.
#[must_use]
pub fn decide_plan_with_mismatch(facts: PlanFacts<'_>, mismatch: Option<PlanReason>) -> PlanVerdict {
    decide_plan_for_item(facts, mismatch, None)
}

/// Decides as [`decide_plan_with_mismatch`], and for a task of an item, whose requirements are `known`, also sends back
/// a plan whose steps do not name them: every step that is not given up needs a `For:` line naming requirements the
/// item has. `None` when the task has no item. A task created before numbered requirements keeps its plan as it reads
/// until a step has a `For:` line.
#[must_use]
pub fn decide_plan_for_item(
    facts: PlanFacts<'_>,
    mismatch: Option<PlanReason>,
    known: Option<&[RequirementId]>,
) -> PlanVerdict {
    if !matches!(
        facts.end,
        RunEnd::Reported {
            outcome: RunOutcome::Done
        }
    ) || !facts.policy.roles().contains(&facts.role)
    {
        return PlanVerdict::Accept;
    }
    let Some(keeping) = facts.keeping else {
        return PlanVerdict::Accept;
    };
    if keeping.stage() == PlanStage::Released {
        return PlanVerdict::Accept;
    }
    let limit = keeping.limit(facts.policy.bounces());
    if limit == 0 {
        return PlanVerdict::Accept;
    }
    let mismatch = if keeping.judging() { mismatch } else { None };
    let tie = known.map(|known| Tie {
        known,
        tied: keeping.requirements_tied(),
        seeded: keeping.seeded_steps(),
    });
    let structural = worker_step_dropped(facts.read, keeping).or_else(|| fault(facts.read, facts.earlier, tie));
    let reason = match (structural, mismatch) {
        (
            Some(PlanReason::Unfinished { steps }),
            Some(PlanReason::Mismatch {
                step,
                title,
                check,
                reason,
                tail,
            }),
        ) => PlanReason::fault_and_mismatch(
            PlanFault::Unfinished { steps },
            StepMismatch {
                step,
                title,
                check,
                reason,
                tail,
            },
        ),
        (
            Some(PlanReason::LostStep { steps }),
            Some(PlanReason::Mismatch {
                step,
                title,
                check,
                reason,
                tail,
            }),
        ) => PlanReason::fault_and_mismatch(
            PlanFault::LostStep { steps },
            StepMismatch {
                step,
                title,
                check,
                reason,
                tail,
            },
        ),
        (Some(fault), _) => fault,
        (None, Some(mismatch)) => mismatch,
        (None, None) => return PlanVerdict::Accept,
    };
    if keeping.spent() < limit {
        PlanVerdict::SendBack(reason)
    } else {
        PlanVerdict::AskHuman(reason)
    }
}

/// Decides what happens to the plan of a task whose run ended as `end`, with what the task kept and what was read.
///
/// The rules, in this order:
///
/// 1. a run that did not report `STATUS: DONE` is accepted, whatever its plan says;
/// 2. a role outside `[plan] roles` is accepted: it keeps no plan, though one it wrote is recorded;
/// 3. a task created before plans, or whose plan the human released, is accepted;
/// 4. a limit of `0` accepts every run;
/// 5. a plan without a fault is accepted;
/// 6. a step of an earlier version that is gone, or renamed to a title no earlier version had for its ID, is a
///    `LostStep`, before a step still to do (`Unfinished`);
/// 7. a send-back below `[plan] bounces` plus what the human granted is a `SendBack`;
/// 8. otherwise the human is asked — `AskHuman` for a task that is not asked already, and for one that is, the same
///    answer: the task waits for the human's reply either way.
#[must_use]
pub fn decide_plan(facts: PlanFacts<'_>) -> PlanVerdict {
    decide_plan_with_mismatch(facts, None)
}

/// A seeded identity is authoritative even before a first end-of-run snapshot exists.
fn worker_step_dropped(read: &PlanRead, keeping: &PlanKeeping) -> Option<PlanReason> {
    let plan = read.plan()?;
    keeping
        .seeded_steps()
        .iter()
        .find(|seed| plan.step(&seed.id).is_none_or(|step| step.title() != seed.title))
        .map(|seed| PlanReason::WorkerStepDropped(seed.id))
}

/// Why the plan a task read has a fault, the first of them being the one reported; `None` when it has none.
fn fault(read: &PlanRead, earlier: &[Plan], tie: Option<Tie<'_>>) -> Option<PlanReason> {
    match read {
        PlanRead::Missing => Some(PlanReason::Missing),
        PlanRead::Unreadable { line, detail } => Some(PlanReason::Unreadable {
            line: *line,
            detail: detail.clone(),
        }),
        PlanRead::Parsed(plan) => lost(earlier, plan)
            .or_else(|| tie.and_then(|tie| untied(plan, tie)))
            .or_else(|| unfinished(plan)),
    }
}

/// What a task of an item is held to: the requirements of the item, and whether the task was created under them.
#[derive(Debug, Clone, Copy)]
struct Tie<'a> {
    /// The requirements the item has.
    known: &'a [RequirementId],
    /// Whether the task was created under numbered requirements; if not, its plan is held to them only once a step
    /// has a `For:` line.
    tied: bool,
    /// The task-file worker steps the harness seeded into the plan: they are the task author's, not the agent's, and
    /// need no `For:` line (#1115). A step is one of them only with the same number and title.
    seeded: &'a [SeededStep],
}

/// The steps of `plan` that are not given up and name no requirement of the item, or name one it does not have;
/// `None` when every such step names only requirements of the item, or the plan is a legacy one that names none. A
/// step the harness seeded is not asked for one (#1115).
fn untied(plan: &Plan, tie: Tie<'_>) -> Option<PlanReason> {
    if !tie.tied && !plan.ties_requirements() {
        return None;
    }
    let mut without = Vec::new();
    let mut unknown = Vec::new();
    let seeded = |step: &Step| {
        tie.seeded
            .iter()
            .any(|seed| seed.id == step.id() && seed.title == step.title())
    };
    for step in plan
        .steps()
        .filter(|step| step.state() != StepState::GivenUp && !seeded(step))
    {
        match step.requirements() {
            Ok(named) if named.is_empty() => without.push(step.id()),
            Ok(named) if named.iter().all(|id| tie.known.contains(id)) => {}
            // A step of a parsed plan always reads; one that does not names nothing the item has.
            Ok(_) | Err(_) => unknown.push(step.id()),
        }
    }
    (!without.is_empty() || !unknown.is_empty()).then(|| PlanReason::NoRequirement {
        without,
        unknown,
        known: tie.known.to_vec(),
    })
}

/// The steps of `plan` that are still to do or in hand, in the order of the plan; `None` when none is.
fn unfinished(plan: &Plan) -> Option<PlanReason> {
    let steps: Vec<ItemId> = plan
        .steps()
        .filter(|step| matches!(step.state(), StepState::Todo | StepState::InHand))
        .map(Step::id)
        .collect();
    (!steps.is_empty()).then_some(PlanReason::Unfinished { steps })
}

/// The titles of the steps `reason` finds lost, each as the last version of `earlier` that had the step gave it, in the
/// order of `reason`; a step no earlier version had is left out. Empty for a reason that loses no step. The daemon keeps
/// them with the send-back, so that the agent is told what to put back (#1113).
#[must_use]
pub fn lost_titles(earlier: &[Plan], reason: &PlanReason) -> Vec<LostTitle> {
    reason
        .lost_steps()
        .iter()
        .filter_map(|id| {
            let step = earlier.iter().rev().find_map(|version| version.step(id))?;
            Some(LostTitle {
                id: *id,
                title: step.title().to_owned(),
            })
        })
        .collect()
}

/// The steps that `newer` no longer has though an earlier version had them — every earlier version counts, so that a
/// step lost by a version that was sent back stays lost — and the steps whose ID `newer` uses for a title no earlier
/// version ever had for that ID; each once, the lost ones first, in the order they first appeared. `None` when it loses
/// none.
fn lost(earlier: &[Plan], newer: &Plan) -> Option<PlanReason> {
    let mut steps: Vec<ItemId> = Vec::new();
    for version in earlier {
        for id in version.compare(newer).disappeared {
            if !steps.contains(&id) {
                steps.push(id);
            }
        }
    }
    // A step is renamed when some earlier version has its ID and no earlier version has that ID with the same title.
    for step in newer.steps() {
        if steps.contains(&step.id()) {
            continue;
        }
        let step_title = step.title();
        // The step must appear in at least one earlier version.
        if !earlier.iter().any(|v| v.step(&step.id()).is_some()) {
            continue;
        }
        // It is renamed only when no earlier version ever had its ID with this title.
        let first_seen = earlier
            .iter()
            .any(|v| v.step(&step.id()).is_some_and(|s| s.title() == step_title));
        if !first_seen {
            steps.push(step.id());
        }
    }
    (!steps.is_empty()).then_some(PlanReason::LostStep { steps })
}
