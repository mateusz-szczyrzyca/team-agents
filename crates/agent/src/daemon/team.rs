//! The life of a team, as decisions: how a `run` forms a team, which item goes to which member, what each member's
//! state on the bus should be, when a team is finished, and what a member's run ending tells the coordinator.
//!
//! Everything here is a function of the state (and the configuration): none of it touches git, the bus or a file. The
//! owner of the state carries out what these functions decide (`owner/teams.rs`), so each decision is tested without a
//! process.

mod assign;
mod close;
mod form;
mod jobs;
mod prompts;

pub(in crate::daemon) use form::{bus_team, cli_of};
mod react;
mod shared;
#[cfg(test)]
mod support;
mod sync;

#[cfg(test)]
pub(super) use self::assign::assignable;
pub(super) use self::assign::{
    Assigned, AssignmentError, agent_name, assignable_with_candidates, item_branch, member_task_branch, start_item,
    task_branch,
};
pub(super) use self::close::{closing_transitions, is_finished, item_in_flight};
#[cfg(test)]
pub(super) use self::form::form;
pub(super) use self::form::{FormError, Formed, TakenIds, Workspace, form_avoiding};
pub(super) use self::jobs::{
    BusJob, DoneNoticeError, NoticeRenderError, StepResults, delegation_again, failure_reason, render_notice,
    render_notice_with_publication, team_done_notification, worker_result_brought, worker_result_conflict,
    worker_step_returned, worker_wait_returned,
};
pub(super) use self::prompts::{
    TeamPromptError, TeamRun, Why, commit_order, shape_pool_worker, shape_with_answers_for_plan,
};
pub(super) use self::react::{
    BusNotice, NoticeError, RequestOutcome, WorkerEnd, lead_takes_work, notice_for, report as worker_report,
    request_outcome,
};
pub(super) use self::shared::shared_agents;
pub(super) use self::sync::reconcile;
