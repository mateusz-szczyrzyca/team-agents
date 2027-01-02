//! Responses: what the daemon answers to a request.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::ProtocolVersion;
use super::request::RequestId;
use crate::cli::RunUsage;
use crate::config::{AbsolutePath, CheckName, Limits, RepoName, StageName};
use crate::decide::control::DecidedBy;
use crate::decide::restart::RestartBlocker;
use crate::decide::slot::{Going, busy_run, limit_for};
use crate::history::HistoryHealth;
use crate::history::{RunStart, Step};
use crate::ids::RunId;
use crate::ids::{AgentName, BranchName, ItemId, RoundId, TaskId, TeamId};
use crate::kinds::Role;
use crate::log::HistoryRow;
use crate::plan::judge::JudgementState;
use crate::state::{
    Acceptance, AcceptanceBy, ChecksRecord, GateRecord, GateResult, IdleCause, ItemPhase, ItemProgress, Member,
    MergeMode, Participant, PullRequest, Question, QuestionState, Review, Round, Run, RunEnd, RunState,
    StageCheckOutcome, StageCheckRecord, StartHold, SubjectDecidedBy, Team, Timestamp,
};
use crate::status::{ItemStatus, RunOutcome, TaskStatus};

/// The answer to one [`Request`](super::Request): the same [`RequestId`] and a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    /// The protocol version, always [`PROTOCOL_VERSION`](super::PROTOCOL_VERSION).
    protocol: ProtocolVersion,
    /// The id of the request this answers.
    pub id: RequestId,
    /// What came of it.
    pub result: Outcome,
    /// Which split parts an answer recorded, or why it recorded none; absent for ordinary answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<String>,
    /// The versions of the daemon that answered, on the answer to a status request; absent from the answers of a daemon
    /// before it told them, and from every other answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_versions: Option<Versions>,
    /// The state of each `[resources.NAME]` of the daemon, on the answer to a status request of protocol 14; absent from
    /// the answers of a daemon before it told them, and from every answer to a client of an older version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<ResourceStatus>,
    /// The end of the restart drain the daemon asked for, on the answer to a status request of protocol 15; absent when
    /// no drain is in force and from every answer to a client of an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_until: Option<Timestamp>,
}

/// One `[resources.NAME]` of the daemon: who holds its device, how many callers wait for it, and the device that is
/// missing when the daemon started, which makes every use of it refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceStatus {
    /// The name of the resource, as the rules file declares it.
    pub name: CheckName,
    /// The task that holds the device, or absent when it is free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<ResourceHolder>,
    /// How many callers wait for the device behind the holder, in first-come order.
    pub waiting: u32,
    /// The path of the first device that cannot be read at start; absent when every device can be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
}

/// The holder of a shared device on a status answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceHolder {
    /// The task that holds the device.
    pub task: TaskId,
    /// What the task uses the device for: its command line, or the name of the stage check that needs it.
    pub what: String,
    /// When the task got the device.
    pub since: Timestamp,
}

/// The versions of the four crates of one build, each taken from its own crate at build time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Versions {
    /// The version of the `agent` crate: the command and the daemon.
    pub agent: String,
    /// The version of the `agent-core` crate.
    pub agent_core: String,
    /// The version of the `agent-runtime` crate.
    pub agent_runtime: String,
    /// The version of the `agent-web` crate.
    pub agent_web: String,
}

/// What came of a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    /// The request was carried out.
    Ok {
        /// What it gives back.
        reply: Reply,
    },
    /// The request was not carried out.
    Error {
        /// Why not.
        error: Failure,
    },
}

/// Outcome and optional log path of a `resource_run` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceRunResult {
    /// How the command ended, or why it was refused.
    pub outcome: ResourceOutcome,
    /// Command log `tasks/<task>/resource-<n>.log`, absent on refusal before launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<AbsolutePath>,
}

/// How a `resource_run` command ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResourceOutcome {
    /// Exited with `code` (`128 + signal` when killed by a signal).
    Exited {
        /// Exit code.
        code: i32,
    },
    /// Stopped after exceeding the resource's `hold_minutes`.
    TimedOut,
    /// Refused before running (undeclared, unusable, or wait expired).
    Refused {
        /// Human-readable reason.
        reason: String,
    },
}

/// Whether a history query's scope covers a run of the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum Coverage {
    /// The scope covers the run, so its steps and usage are part of the answer.
    Covered,
    /// Only a row of the answer refers to the run; its steps are not part of the answer.
    RowOnly,
}
/// Implements the boolean wire encoding of a two-variant enum.
macro_rules! bool_enum {
    ($enum:ty, $yes:ident, $no:ident) => {
        impl From<bool> for $enum {
            fn from(value: bool) -> Self {
                if value { Self::$yes } else { Self::$no }
            }
        }
        impl From<$enum> for bool {
            fn from(value: $enum) -> bool {
                value == <$enum>::$yes
            }
        }
    };
}
bool_enum!(Coverage, Covered, RowOnly);
/// Whether a run of a history answer has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum HistoryEnd {
    /// The run ended; a covered run that ended is complete.
    Ended,
    /// The run has not ended.
    Going,
}
bool_enum!(HistoryEnd, Ended, Going);
/// One run of a history answer: its start, whether the query's scope covers it, and whether it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRun {
    /// The start of the run.
    pub start: RunStart,
    /// Whether the scope covers the run, so its steps and usage are part of the answer.
    pub covered: Coverage,
    /// Whether the run ended; a covered run that ended is complete.
    pub ended: HistoryEnd,
}
/// A run's stream context and cost; cost keeps its bits so the answer is `Eq`; a missing part stays `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryUsage {
    /// Tokens of the context of the run's first model call; none when the stream does not show one.
    pub first_context: Option<u64>,
    /// Tokens of the context of the run's last model call; none when the stream does not show one.
    pub last_context: Option<u64>,
    /// Output tokens the model wrote over the run; none when the stream does not show one.
    pub tokens_written: Option<u64>,
    /// The bits of the cost in US dollars the CLI reported; none when it reports none.
    pub cost_usd_bits: Option<u64>,
}
impl From<RunUsage> for HistoryUsage {
    fn from(usage: RunUsage) -> Self {
        Self {
            first_context: usage.first_context,
            last_context: usage.last_context,
            tokens_written: usage.tokens_written,
            cost_usd_bits: usage.cost_usd.map(f64::to_bits),
        }
    }
}
impl From<HistoryUsage> for RunUsage {
    fn from(usage: HistoryUsage) -> Self {
        Self {
            first_context: usage.first_context,
            last_context: usage.last_context,
            tokens_written: usage.tokens_written,
            cost_usd: usage.cost_usd_bits.map(f64::from_bits),
        }
    }
}
/// A proposal filtered for the authenticated reader, with public progress counts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalView {
    /// Retained request and only the votes this reader may see.
    pub proposal: crate::state::Proposal,
    /// Configured supervisors who have not voted, including none for an absent proposer.
    pub missing: usize,
    /// A human decision makes all votes public and prevents further votes.
    pub resolved: bool,
}

/// What a request that was carried out gives back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    /// Proposal views redacted for the authenticated reader.
    Proposals {
        /// Saved proposals and their visible votes.
        proposals: Vec<ProposalView>,
    },
    /// A supervisor change retained for agreement without executing it.
    Proposed {
        /// The persisted proposal identifier.
        id: crate::state::ProposalId,
    },
    /// Only the first acknowledgement of a queued room part receives its credential.
    RoomTurnStarted {
        /// Authority delivered exclusively to the carrying run.
        credential: super::ControlToken,
    },
    /// The authenticated supervisor's queued turn, absent when there is no assignment.
    RoomTurn {
        /// Only the assigned supervisor receives its part and context.
        assignment: Option<super::RoomTurnAssignment>,
    },
    /// A room page, or the single entry just appended.
    Room {
        /// Entries in conversation order.
        entries: Vec<crate::state::RoomEntry>,
        /// Another read after the last entry can return more entries.
        more: bool,
    },
    /// `run`: the team that was started and the tasks of its crew.
    Started {
        /// The team.
        team: TeamId,
        /// Its tasks: the coordinator's (or the solo agent's) first, then the members', then the workers'.
        tasks: Vec<TaskId>,
        /// The agents of the team that work in another open team too, with that team and their task there; absent
        /// from the reply of a daemon before it told them, and when no agent is shared.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        shared: Vec<SharedAgent>,
    },
    /// `remove`: what was taken away with the team, and what stayed with the reason.
    Removed {
        /// The removal, in full.
        removal: Box<Removal>,
    },
    /// `add`: the agent that joined the team, the task it got and the coordinator it works under.
    Added {
        /// The team.
        team: TeamId,
        /// The task the agent got in the team.
        task: TaskId,
        /// The round the team works on.
        round: RoundId,
        /// Whether a solo agent became the coordinator of the team with this addition.
        became_coordinator: bool,
        /// The coordinator of the team.
        lead: AgentName,
    },
    /// `accept`: the accepting team the human closed as done.
    Accepted {
        /// The team that was accepted and closed.
        team: TeamId,
    },
    /// `unhold`: the holds the human lifted.
    Unheld {
        /// The agents and investigators whose provider refusal was forgotten, in name order; empty when none was held.
        agents: Vec<AgentName>,
        /// Whether the pause of the named account was ended too.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        account_pause_ended: bool,
    },
    /// `status`: the teams in short.
    Teams {
        /// One summary for each team asked for.
        teams: Vec<TeamSummary>,
    },
    /// `status`: the teams in short, when the history that records what happens to them is not whole — it could not be
    /// opened, or it lost records. A history that is written and whole is not mentioned: the answer is [`Reply::Teams`].
    Overview {
        /// One summary for each team asked for.
        teams: Vec<TeamSummary>,
        /// What the history is doing and how many records it lost.
        history: HistoryHealth,
    },
    /// `show` of a team: the whole record.
    Team {
        /// The team.
        team: Box<Team>,
    },
    /// `show` of a round: its item, its state, the tasks that worked for it, its pull request and its review passes.
    Round {
        /// The round, in full.
        round: Box<RoundDetail>,
    },
    /// `show` of a task: its record.
    Task {
        /// The team the task is in.
        team: TeamId,
        /// The member's role in it.
        role: Role,
        /// The member and its task.
        member: Box<Member>,
    },
    /// `answer`, `stop`, `pause`, `unpause`, `resume` and `say`: the tasks the command reached.
    Applied {
        /// The tasks that changed or received it.
        tasks: Vec<TaskId>,
        /// A room post kept the entry of this identifier: the one just appended, or, when the
        /// post carried a request id its author had already sent, the entry that first send
        /// wrote. Absent from the other commands' acknowledgements (older daemons answer without
        /// the field, so deserializing defaults to none).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry: Option<crate::state::RoomId>,
    },
    /// `resume`, when a task it reached was stopped again because it has no open round to run for.
    /// Older negotiated formats project this result to [`Reply::Applied`].
    ResumedOutsideRound {
        /// The tasks the resume reached, those of `outside` included.
        tasks: Vec<TaskId>,
        /// The tasks of `tasks` that were stopped again: each is in no open round and is not its team's coordinator.
        outside: Vec<TaskId>,
    },
    /// `gate`: what the gate said, without the state of the tree. The daemon answers with [`Reply::GateRecorded`]
    /// instead; this reply stays so that a client that knows it is still read.
    Gate {
        /// The result.
        result: GateResult,
    },
    /// `gate`: what the daemon recorded about the run, with the state of the tree it ran on.
    GateRecorded {
        /// The record.
        record: GateRecord,
    },
    /// `worker_requests`: the requests for workers that runs of the asked task made, oldest first. A task that made
    /// none answers an empty list.
    WorkerRequests {
        /// The requests.
        requests: Vec<crate::decide::worker_steps::TaskRequest>,
    },
    /// `resource_run`: how the command ended, or why it was not run. The daemon answers with it once the command has
    /// ended, timed out or been refused; a refusal is an answer, not a failure of the request.
    ResourceRun {
        /// The result.
        result: ResourceRunResult,
    },
    /// `subscribe`: the teams subscribed to as they are now, in short; the events follow on this connection and
    /// change them from this state on, so a dashboard starts without a gap or a race. A client keeps the summaries
    /// up to date with [`EventKind::apply_to`](super::EventKind::apply_to): each `team_updated` event carries the
    /// whole new summary of its team.
    Subscribed {
        /// One summary for each team subscribed to.
        teams: Vec<TeamSummary>,
    },
    /// `notify`: the daemon will file the notification for the human, with the sender it names.
    Notified {
        /// The sender of the notification, as `From:` names it.
        from: String,
    },
    /// `history`: the selected rows, oldest first, and the runs, steps and usage of their scope.
    History {
        /// The selected rows.
        rows: Vec<HistoryRow>,
        /// The runs of the rows and the scope, and whether the scope covers and ended them.
        runs: Vec<HistoryRun>,
        /// The steps of the covered runs, oldest first.
        steps: Vec<Step>,
        /// What each run's stream told of its context and cost.
        usage: std::collections::BTreeMap<RunId, HistoryUsage>,
        /// The first run not served by this answer, for the next page; absent when the scope is done.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continuation: Option<RunId>,
    },
    /// `history_view`: one view of `agent log`, rendered from the history by the daemon as text.
    HistoryText {
        /// The rendered text: the story, or the records as JSON lines.
        text: String,
        /// The cursor of a followed view, absent when the view is not followed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<i64>,
    },
    /// `restart-check`: what a restart of the daemon would cut now, in the order of the daemon's work; empty when a
    /// restart cuts nothing.
    RestartCheck {
        /// One blocker for each run, pool worker, harness-owed round or stage job in progress.
        blockers: Vec<RestartBlocker>,
    },
    /// `drain_for_restart`: the daemon starts no new run until the lease ends; the acknowledgement carries its end.
    DrainForRestart {
        /// When the lease the daemon recorded ends.
        until: Timestamp,
    },
}

/// Why a request was not carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    /// What kind of failure it is, for the client to act on.
    pub kind: FailureKind,
    /// What went wrong and, where possible, what to do instead; for the human, with no internals.
    pub message: String,
}

/// The kinds of failure a client can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The request is well-formed but asks for something that makes no sense: an unknown agent, a worker as coordinator,
    /// answers that do not fit the questions.
    Invalid,
    /// The team or task asked for is not there.
    NotFound,
    /// The task's state does not allow it now: stopping a task that is done, answering questions not asked.
    Conflict,
    /// The harness refuses to start: too many investigators in the team for two outside reviewers.
    Refused,
    /// The daemon failed; the details are in its log.
    Internal,
}

/// Why a swap of a task to another agent was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "refusal", rename_all = "snake_case", deny_unknown_fields)]
pub enum SwapRefusal {
    /// The agent is not configured.
    #[error("unknown agent {agent}: it is not in agents.toml")]
    UnknownAgent {
        /// The agent name.
        agent: AgentName,
    },
    /// The task is already held by this agent.
    #[error("{task} is already held by {agent}")]
    SameHolder {
        /// The task.
        task: TaskId,
        /// The agent holding it.
        agent: AgentName,
    },
    /// The agent is already in the team.
    #[error("{agent} is already in {team} as {task}")]
    InTeam {
        /// The agent name.
        agent: AgentName,
        /// The team.
        team: TeamId,
        /// The task in that team.
        task: TaskId,
    },
    /// The agent has a run going in another task.
    #[error("{agent} runs {task} now; swap when it is free")]
    InRun {
        /// The agent name.
        agent: AgentName,
        /// The task.
        task: TaskId,
    },
    /// A worker cannot hold a task of a team.
    #[error("{agent} is a worker of [tiers] workers: give it no task of a team")]
    Worker {
        /// The agent name.
        agent: AgentName,
    },
    /// A worker or reviewer task cannot be swapped.
    #[error("{task} is a {role}'s task: swap takes a solo, coordinator or member task")]
    Role {
        /// The task.
        task: TaskId,
        /// The role.
        role: Role,
    },
    /// The task is done or in a closed team.
    #[error("{task} is done: nothing to swap")]
    Done {
        /// The task.
        task: TaskId,
    },
}

impl From<SwapRefusal> for Failure {
    fn from(refusal: SwapRefusal) -> Self {
        let kind = match &refusal {
            SwapRefusal::UnknownAgent { .. } | SwapRefusal::Worker { .. } => FailureKind::Invalid,
            SwapRefusal::SameHolder { .. }
            | SwapRefusal::InTeam { .. }
            | SwapRefusal::InRun { .. }
            | SwapRefusal::Role { .. }
            | SwapRefusal::Done { .. } => FailureKind::Conflict,
        };
        Self {
            kind,
            message: refusal.to_string(),
        }
    }
}

/// Why an agent cannot be added to a round's team. Each line is the answer's text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddRefusal {
    /// The round is not in the state.
    #[error("unknown round {round}")]
    UnknownRound {
        /// The round asked for.
        round: RoundId,
    },
    /// The round is closed: its team takes no member.
    #[error("{round} is closed: add an agent to an open round")]
    RoundClosed {
        /// The round.
        round: RoundId,
    },
    /// The team is stopped: every task of its crew is stopped, failed or done.
    #[error("{team} is stopped: resume it first")]
    TeamStopped {
        /// The team.
        team: TeamId,
    },
    /// The team is paused: no task of it runs until it is unpaused.
    #[error("{team} is paused: unpause it first")]
    TeamPaused {
        /// The team.
        team: TeamId,
    },
    /// The agent is not configured.
    #[error("unknown agent {agent}: it is not in agents.toml")]
    UnknownAgent {
        /// The agent name.
        agent: AgentName,
    },
    /// A worker serves every team through `delegate` and holds no task of a team.
    #[error("{agent} is a worker of [tiers] workers: workers serve every team through delegate")]
    Worker {
        /// The agent name.
        agent: AgentName,
    },
    /// The agent already has a task in the team.
    #[error("{agent} is already in {team} as {task}")]
    InTeam {
        /// The agent name.
        agent: AgentName,
        /// The team.
        team: TeamId,
        /// The task the agent has in it.
        task: TaskId,
    },
    /// The agent holds a task of another team that is not over: one agent, one place.
    #[error("{agent} holds {task} in {team}: add it when that team ends")]
    InOtherTeam {
        /// The agent name.
        agent: AgentName,
        /// The task it holds.
        task: TaskId,
        /// The team that holds it.
        team: TeamId,
    },
    /// The agent has a run going in a task.
    #[error("{agent} runs {task} now: add it when it is free")]
    InRun {
        /// The agent name.
        agent: AgentName,
        /// The task with the run.
        task: TaskId,
    },
    /// The agent's provider or account is paused, so it takes no new work.
    #[error("{agent} takes no new work now: its provider or account is paused")]
    Unavailable {
        /// The agent name.
        agent: AgentName,
    },
}

/// The failure kinds of the refusals of `add`: a missing round or agent, a bad agent, and a state that does not allow it.
impl From<AddRefusal> for Failure {
    fn from(refusal: AddRefusal) -> Self {
        let kind = match &refusal {
            AddRefusal::UnknownRound { .. } => FailureKind::NotFound,
            AddRefusal::UnknownAgent { .. } | AddRefusal::Worker { .. } => FailureKind::Invalid,
            AddRefusal::RoundClosed { .. }
            | AddRefusal::TeamStopped { .. }
            | AddRefusal::TeamPaused { .. }
            | AddRefusal::InTeam { .. }
            | AddRefusal::InOtherTeam { .. }
            | AddRefusal::InRun { .. }
            | AddRefusal::Unavailable { .. } => FailureKind::Conflict,
        };
        Self {
            kind,
            message: refusal.to_string(),
        }
    }
}

/// What `remove` took away with a team, and what it could not take away: the answer names each of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Removal {
    /// The team removed.
    pub team: TeamId,
    /// The tasks of the team that had a run going and were stopped first (`--force`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<TaskId>,
    /// The tasks removed from daemon state; any files cleanup could not remove are named in `left_behind`.
    pub tasks: Vec<TaskId>,
    /// The git bundle of the unmerged branches, absent when every branch was already in the base branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<AbsolutePath>,
    /// The branches in the bundle: each has commits the base branch does not have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundled: Vec<BranchName>,
    /// The local branches of the team that were deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<BranchName>,
    /// The open pull requests of the team that were closed with a comment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_pull_requests: Vec<crate::state::PrNumber>,
    /// Worktrees found with uncommitted tracked changes, whether cleanup removes them or leaves them behind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_worktrees: Vec<AbsolutePath>,
    /// The bytes of the worktrees and task directories removed.
    pub freed_bytes: u64,
    /// What could not be removed after the team left the state, with the reason: it stays on disk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_behind: Vec<String>,
}

/// One failed check of an accepting team, with the outcome it ended with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptanceCheck {
    /// The check's name in `before_task_closes`.
    pub name: CheckName,
    /// How the check ended: failed or timed out.
    pub outcome: StageCheckOutcome,
}

/// Where a team is in its `before_task_closes` checks, as `agent status` and its JSON show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum AcceptanceSummary {
    /// Every item is done; the checks have not started.
    Pending,
    /// The checks run on the base branch's `commit`.
    Checking {
        /// The commit of the base branch whose checks run.
        commit: crate::state::CommitId,
        /// When the checks started.
        since: Timestamp,
    },
    /// The checks failed on `commit`; the team stays open until they pass or the base moves.
    Failed {
        /// The commit of the base branch whose checks failed.
        commit: crate::state::CommitId,
        /// The failed checks with their outcomes, in the order of the stage.
        checks: Vec<AcceptanceCheck>,
        /// When the failure was recorded.
        since: Timestamp,
        /// When the failed checks are tried again.
        next_look: Timestamp,
    },
    /// The checks passed; the team is closed.
    Accepted {
        /// When the checks passed.
        at: Timestamp,
        /// What accepted the team.
        by: AcceptanceBy,
    },
}

impl From<&Acceptance> for AcceptanceSummary {
    fn from(acceptance: &Acceptance) -> Self {
        match acceptance {
            Acceptance::Pending => Self::Pending,
            Acceptance::Checking { commit, since } => Self::Checking {
                commit: commit.clone(),
                since: *since,
            },
            Acceptance::Failed {
                commit,
                checks,
                since,
                next_look,
            } => Self::Failed {
                commit: commit.clone(),
                checks: checks
                    .iter()
                    .map(|name| AcceptanceCheck {
                        name: name.clone(),
                        outcome: StageCheckOutcome::Failed,
                    })
                    .collect(),
                since: *since,
                next_look: *next_look,
            },
            Acceptance::Accepted { at, by } => Self::Accepted {
                at: *at,
                by: by.clone(),
            },
        }
    }
}

impl AcceptanceSummary {
    /// Refines the outcomes of the failed checks from the newest matching `before_task_closes` stage records.
    #[must_use]
    pub fn with_stage_records(mut self, records: &[StageCheckRecord]) -> Self {
        let Self::Failed { commit, checks, .. } = &mut self else {
            return self;
        };
        for check in checks {
            let newest = records
                .iter()
                .filter(|record| {
                    record.stage == StageName::BeforeTaskCloses
                        && record.check == check.name
                        && record.commit == *commit
                })
                .max_by_key(|record| record.finished_at);
            if let Some(record) = newest {
                check.outcome = record.outcome;
            }
        }
        self
    }
}

/// A team in short: for `status` and the dashboard's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamSummary {
    /// The team's ID.
    pub id: TeamId,
    /// The repository.
    pub repo: RepoName,
    /// What the team's task is, in words: the `Short desc:` of its task list or the one derived from its brief; absent
    /// from a daemon before it told it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_desc: Option<String>,
    /// When the team was started.
    pub created_at: Timestamp,
    /// What happens to an approved pull request.
    pub merge: MergeMode,
    /// How many items are in each status.
    pub items: ItemCounts,
    /// The rounds of the team, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<Round>,
    /// Approved split plans, absent from replies written before split execution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splits: Vec<crate::state::split::SplitPlan>,
    /// Executors of split rounds, retained after their parent advances.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub part_assignments: std::collections::BTreeMap<RoundId, AgentName>,
    /// Items blocked by a capability absent from the crew; omitted by older daemons.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tier_waits: std::collections::BTreeMap<crate::ids::ItemId, crate::kinds::Tier>,
    /// The crew and the reviewers.
    pub members: Vec<MemberSummary>,
    /// What the team's investigators did, absent from a daemon before it kept them and from a team that has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activities: Vec<crate::state::Activity>,
    /// Plans of the tasks of the team, keyed by task ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub task_plans: std::collections::BTreeMap<TaskId, Vec<PlanStepSummary>>,
    /// The shares of the team's items, in the order they were opened; omitted by daemons and clients before protocol 11.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<crate::state::ShareRecord>,
    /// The failed `before_task_starts` checks that hold the team; absent when the team is not held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_hold: Option<StartHold>,
    /// Where the team is in its `before_task_closes` checks; absent for a team that closes as soon as its items are done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<AcceptanceSummary>,
}

/// An agent of a team that has just started and that works in another open team too: `agent run` names it, since
/// both of its sessions are on the bus at once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedAgent {
    /// The agent.
    pub agent: AgentName,
    /// The other open team it is in.
    pub team: TeamId,
    /// Its task in that team.
    pub task: TaskId,
}

/// A round in full: for `show` of a round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundDetail {
    /// The obligation of an idle open round, absent from older daemon replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    /// Assignment times and failed investigators, absent before schema 9.
    #[serde(
        default,
        deserialize_with = "crate::protocol::finding_map::deserialize_map",
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub opinion_attempts: std::collections::BTreeMap<NonZeroU32, Vec<crate::state::OpinionAttempt>>,
    /// Independent opinions belonging to the round, absent before schema 8.
    #[serde(
        default,
        deserialize_with = "crate::protocol::finding_map::deserialize_map",
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub opinions: std::collections::BTreeMap<NonZeroU32, crate::state::SecondOpinion>,
    /// Permanent findings of the pull request, omitted for legacy rounds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<crate::state::RecordedFinding>,
    /// The team the round is of.
    pub team: TeamId,
    /// The round: its ID, its item, when it was opened and whether it is closed.
    pub round: Round,
    /// The round's item; none for the whole work of a team whose list has no items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<RoundItem>,
    /// The tasks that worked for the round, in the order of the team (the crew, then the reviewers), each with the runs
    /// that named the round.
    pub tasks: Vec<RoundTask>,
    /// The pull request of the round's item, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PullRequest>,
    /// The review passes of the pull request, oldest first: each fix pass, then the reviews of the pass that is going.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_passes: Vec<ReviewPass>,
    /// Plans of the tasks of the round, keyed by task ID.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub task_plans: std::collections::BTreeMap<TaskId, Vec<PlanStepSummary>>,
    /// The status of each task of the round when the reply was made; absent from older daemons' replies.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub statuses: std::collections::BTreeMap<TaskId, TaskStatus>,
    /// The newest stage check record of each stage and check of the round's lead task; absent when it has none.
    #[serde(
        default,
        deserialize_with = "deserialize_newest_stages",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub stages: Vec<StageCheckRecord>,
    /// The allowances of the round's item that someone other than the human gave; absent when there are none and from
    /// older daemons' replies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_by: Vec<SubjectDecidedBy>,
}

/// The item of a round in short.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundItem {
    /// The item's ID.
    pub id: ItemId,
    /// Its title in the task list.
    pub title: String,
    /// Where it is now.
    pub status: ItemStatus,
}

/// A task that worked for a round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundTask {
    /// The task.
    pub task: TaskId,
    /// Its role in the team.
    pub role: Role,
    /// Who works in it.
    pub agent: Participant,
    /// The git worktree it works in.
    pub worktree: AbsolutePath,
    /// The branch it works on.
    pub branch: BranchName,
    /// The runs that named the round, oldest first.
    pub runs: Vec<Run>,
}

/// The reviews asked for one head of a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPass {
    /// The reviews, in the order asked.
    pub reviews: Vec<Review>,
}

/// A step of a task's plan in short, for status displays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStepSummary {
    /// The step ID.
    pub id: ItemId,
    /// The step state, serialized as its plan mark.
    pub mark: crate::plan::StepState,
    /// The step's title.
    pub title: String,
    /// The settled state for a done step, if judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<JudgementState>,
    /// Why it was settled this way, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How many items of a task list are in each status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemCounts {
    /// Items not started.
    pub pending: u32,
    /// Items a member works on, fix passes included.
    pub in_progress: u32,
    /// Items whose pull request waits for its reviews.
    pub in_review: u32,
    /// Items both reviews approve.
    pub approved: u32,
    /// Items merged or listed as done.
    pub done: u32,
}

impl ItemCounts {
    /// The number of items in `status`.
    #[must_use]
    pub const fn get(&self, status: ItemStatus) -> u32 {
        match status {
            ItemStatus::Pending => self.pending,
            ItemStatus::InProgress => self.in_progress,
            ItemStatus::InReview => self.in_review,
            ItemStatus::Approved => self.approved,
            ItemStatus::Done => self.done,
        }
    }
}

/// A member in short.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberSummary {
    /// The member's task.
    pub task: TaskId,
    /// Who works in it.
    pub agent: Participant,
    /// Its role.
    pub role: Role,
    /// Where the task is in its life.
    pub status: TaskStatus,
    /// The number of the questions that wait for the human, if there are any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_question: Option<NonZeroU32>,
    /// How many times the ladder started the task in a new session, if it did; absent from older daemons' replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_sessions: Option<NonZeroU32>,
    /// The agent that held the task before the one that holds it now, when another took it over; absent otherwise and
    /// from older daemons' replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<AgentName>,
    /// How often the lead returned the item this member holds, once it did; absent otherwise and from older daemons'
    /// replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned: Option<Returned>,
    /// The run that holds the agent of this queued task, which the task waits for; absent when the task starts as soon
    /// as the daemon can, and from older daemons' replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_for: Option<RunElsewhere>,
    /// Why the member's task failed, when the reason is one worth naming; absent otherwise and from older daemons'
    /// replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_reason: Option<String>,
    /// Why the member's task is stopped or waiting; absent otherwise and from older daemons' replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<IdleCause>,
    /// The questions of the member that someone other than the human answered, oldest first; absent when the human
    /// answered all and from older daemons' replies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered: Vec<AnsweredQuestion>,
}

/// A question of a task that someone other than the human answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnsweredQuestion {
    /// The number of the questions.
    pub number: NonZeroU32,
    /// Who answered them.
    pub by: DecidedBy,
    /// When the answers arrived.
    pub at: crate::state::Timestamp,
}

/// The run of an agent in another task, which a queued task of the same agent waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunElsewhere {
    /// The team of the run that holds the agent.
    pub team: TeamId,
    /// The task of the run that holds the agent.
    pub task: TaskId,
}

/// How often the lead sent the work of an item back to the member that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Returned {
    /// The item.
    pub item: ItemId,
    /// How many returns were counted: the member ran again after each.
    pub counted: NonZeroU32,
    /// `[replacement] rejections` as the daemon knows it; absent when the key is `0` (never) and from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<NonZeroU32>,
}

impl ItemCounts {
    /// Counts one more item in `status`.
    const fn count(&mut self, status: ItemStatus) {
        let slot = match status {
            ItemStatus::Pending => &mut self.pending,
            ItemStatus::InProgress => &mut self.in_progress,
            ItemStatus::InReview => &mut self.in_review,
            ItemStatus::Approved => &mut self.approved,
            ItemStatus::Done => &mut self.done,
        };
        *slot = slot.saturating_add(1);
    }
}

impl MemberSummary {
    /// The summary of `member`, who has `role` in the team.
    fn of(role: Role, member: &Member) -> Self {
        Self {
            task: member.task().clone(),
            agent: member.agent().clone(),
            role,
            status: member.status(),
            open_question: member.open_question().map(Question::number),
            new_sessions: member.renewals().and_then(|renewals| NonZeroU32::new(renewals.used())),
            held_by: member.past_holders().last().map(|held| held.agent.agent_name()),
            returned: None,
            waits_for: None,
            failed_reason: failed_reason_of(member),
            idle: member.idle(),
            answered: member
                .questions()
                .iter()
                .filter_map(|question| match question.state() {
                    QuestionState::Answered { by: Some(by), at, .. } => Some(AnsweredQuestion {
                        number: question.number(),
                        by: by.clone(),
                        at: *at,
                    }),
                    QuestionState::Open | QuestionState::Answered { by: None, .. } => None,
                })
                .filter(|answer| !matches!(answer.by, DecidedBy::Human))
                .collect(),
        }
    }
}

/// Why `member`'s task lies failed, when its last trouble is one worth telling on the status line: a failed task
/// already retried once for a no-tool run names that, because it is a configuration problem, not ordinary work. The
/// status column already says `failed`; the reason says of what. It is told only of the run that used the retry: the
/// immediate run of the last renewal that reported FAILED without a tool; a retry that called a tool, a failure after
/// the retry succeeded, or a later run — of the same or of a later session — is a different trouble.
fn failed_reason_of(member: &Member) -> Option<String> {
    if member.status() == TaskStatus::Failed
        && member
            .renewals()
            .is_some_and(|renewals| renewals.reason() == crate::decide::ladder::Trouble::NoToolCall)
        && member.is_the_renewed_run()
        && member.runs().last().is_some_and(|run| {
            matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Failed
                    },
                    ..
                }
            ) && !run.used_tool()
        })
    {
        Some("two runs ended without calling a tool".to_owned())
    } else {
        None
    }
}

impl RoundDetail {
    /// The round `round` of `team`, with the `tasks` that worked for it: its pull request and its review passes are
    /// those of its item, which the state keeps (the reviews of the pass that was approved are not kept once the item
    /// is done).
    #[must_use]
    pub fn new(team: &Team, round: &Round, tasks: Vec<RoundTask>) -> Self {
        let progress = round.item().and_then(|item| team.item(item));
        let pr = round
            .delivered_by()
            .or_else(|| round.part_pull_request())
            .cloned()
            .or_else(|| {
                progress.and_then(|progress| match progress.phase() {
                    ItemPhase::InReview { pr, .. }
                    | ItemPhase::Fixing { pr, .. }
                    | ItemPhase::Approved { pr, .. }
                    | ItemPhase::Done {
                        completion: crate::state::Completion::Merged { pr, .. },
                    } => Some(pr.clone()),
                    ItemPhase::Pending
                    | ItemPhase::InProgress { .. }
                    | ItemPhase::Done {
                        completion: crate::state::Completion::Listed,
                    } => None,
                })
            });
        let mut review_passes: Vec<ReviewPass> = progress
            .map(|progress| {
                progress
                    .fix_passes()
                    .iter()
                    .map(|pass| ReviewPass {
                        reviews: pass.requested_by.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(ItemPhase::InReview { reviews, .. } | ItemPhase::Approved { reviews, .. }) =
            progress.map(ItemProgress::phase)
        {
            review_passes.push(ReviewPass {
                reviews: reviews.clone(),
            });
        }
        let item = progress.and_then(|progress| {
            team.task_list().list().item(progress.id()).map(|listed| RoundItem {
                id: progress.id(),
                title: listed.title.clone(),
                status: progress.status(),
            })
        });
        Self {
            waiting: None,
            stages: Vec::new(),
            allowed_by: Vec::new(),
            team: team.id().clone(),
            round: round.clone(),
            item,
            tasks,
            pr,
            review_passes,
            task_plans: std::collections::BTreeMap::new(),
            statuses: std::collections::BTreeMap::new(),
            opinion_attempts: progress
                .and_then(ItemProgress::findings)
                .map(|ledger| {
                    ledger
                        .opinions()
                        .keys()
                        .filter_map(|number| {
                            let attempts = ledger.opinion_attempts(*number);
                            if attempts.is_empty() {
                                None
                            } else {
                                Some((*number, attempts.to_vec()))
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
            opinions: progress
                .and_then(ItemProgress::findings)
                .map(|ledger| ledger.opinions().clone())
                .unwrap_or_default(),
            findings: progress
                .and_then(ItemProgress::findings)
                .map(|ledger| ledger.entries().to_vec())
                .unwrap_or_default(),
        }
    }

    /// The reply `self` with the status of each task of the round as it was when the reply was made.
    #[must_use]
    pub fn with_statuses(mut self, statuses: std::collections::BTreeMap<TaskId, TaskStatus>) -> Self {
        self.statuses = statuses;
        self
    }

    /// The reply `self` with the newest stage check record of each stage and check from `records`.
    #[must_use]
    pub fn with_stages(mut self, records: &[StageCheckRecord]) -> Self {
        self.stages = newest_stage_records(records);
        self
    }

    /// The reply `self` with the allowances of the round's item that someone other than the human gave, from `record`.
    #[must_use]
    pub fn with_allowed_by(mut self, record: &ChecksRecord) -> Self {
        self.allowed_by = self
            .round
            .item()
            .and_then(|item| record.items.get(&item))
            .map(|held| {
                held.allowed_by
                    .iter()
                    .filter(|entry| !matches!(entry.by, DecidedBy::Human))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self
    }
}

/// The newest record of each stage and check in `records`, in the order each pair first appears.
fn newest_stage_records(records: &[StageCheckRecord]) -> Vec<StageCheckRecord> {
    let mut newest: Vec<StageCheckRecord> = Vec::new();
    for record in records {
        let found = newest
            .iter()
            .position(|known| known.stage == record.stage && known.check == record.check);
        match found {
            Some(index) => {
                if let Some(known) = newest.get_mut(index)
                    && record.finished_at >= known.finished_at
                {
                    *known = record.clone();
                }
            }
            None => newest.push(record.clone()),
        }
    }
    newest
}

/// Deserializes the stage records of a round and keeps only the newest record of each stage and check.
fn deserialize_newest_stages<'de, D>(deserializer: D) -> Result<Vec<StageCheckRecord>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let records = Vec::<StageCheckRecord>::deserialize(deserializer)?;
    Ok(newest_stage_records(&records))
}

impl TeamSummary {
    /// The summary of `team` with the description of its task, which the daemon tells: the one its task list gives, or
    /// the one derived from its brief. [`TeamSummary::from`] leaves it out.
    #[must_use]
    pub fn described(team: &Team) -> Self {
        let mut summary = Self::from(team);
        summary.short_desc = Some(team.task_list().list().display_short_desc());
        summary
    }
}

impl From<&Team> for TeamSummary {
    fn from(team: &Team) -> Self {
        let mut items = ItemCounts::default();
        for item in team.items() {
            items.count(item.status());
        }
        let crew = team.crew().roster().into_iter();
        let reviewers = team
            .reviewers()
            .iter()
            .map(|member| (member.role().unwrap_or(Role::Reviewer), member));
        Self {
            id: team.id().clone(),
            repo: team.repo().clone(),
            short_desc: None,
            created_at: team.created_at(),
            merge: team.merge(),
            items,
            rounds: team.rounds().to_vec(),
            splits: team.splits().to_vec(),
            tier_waits: team.tier_waits().clone(),
            part_assignments: team.part_assignments().clone(),
            members: crew
                .chain(reviewers)
                .map(|(role, member)| {
                    let mut summary = MemberSummary::of(role, member);
                    summary.returned = returned_by(team, member);
                    summary
                })
                .collect(),
            activities: team.activities().to_vec(),
            task_plans: std::collections::BTreeMap::new(),
            shares: team.shares().to_vec(),
            start_hold: team.start_hold().cloned(),
            acceptance: team.acceptance().map(AcceptanceSummary::from),
        }
    }
}

/// Marks each queued member whose agent holds its run limit with the run that holds it, as `waits_for`; the other members
/// keep none. `going` lists the runs that go over every team, and `limits` gives the limit of each tier.
pub fn mark_runs_elsewhere(members: &mut [MemberSummary], going: &[Going], limits: &Limits) {
    for member in members.iter_mut().filter(|member| member.status == TaskStatus::Queued) {
        let limit = limit_for(limits, member.agent.tier());
        member.waits_for = busy_run(&member.agent.agent_name(), limit, going).map(|run| RunElsewhere {
            team: run.team.clone(),
            task: run.task.clone(),
        });
    }
}

impl Response {
    /// The answer `reply` to request `id`.
    #[must_use]
    pub const fn ok(id: RequestId, reply: Reply) -> Self {
        Self {
            protocol: ProtocolVersion,
            id,
            result: Outcome::Ok { reply },
            split: None,
            daemon_versions: None,
            resources: Vec::new(),
            drain_until: None,
        }
    }

    /// The refusal of request `id`.
    #[must_use]
    pub const fn error(id: RequestId, error: Failure) -> Self {
        Self {
            protocol: ProtocolVersion,
            id,
            result: Outcome::Error { error },
            split: None,
            daemon_versions: None,
            resources: Vec::new(),
            drain_until: None,
        }
    }
}

impl TeamSummary {
    /// The summary with `limit`, the `[replacement] rejections` of the daemon, told to every count of returns; `0` is no
    /// limit.
    #[must_use]
    pub fn with_rejection_limit(mut self, limit: u32) -> Self {
        for returned in self.members.iter_mut().filter_map(|member| member.returned.as_mut()) {
            returned.limit = NonZeroU32::new(limit);
        }
        self
    }
}

/// How often the lead returned the item that `member` holds in `team`; `None` when it holds none, or none that was
/// returned and run again after.
fn returned_by(team: &Team, member: &Member) -> Option<Returned> {
    team.items().iter().find_map(|progress| {
        let (ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }) = progress.phase() else {
            return None;
        };
        if assignee.as_str() != member.agent().name() {
            return None;
        }
        let part = team
            .rounds()
            .iter()
            .find(|round| round.item() == Some(progress.id()) && matches!(round.life(), crate::state::RoundLife::Open))
            .and_then(crate::state::Round::part);
        let counted = NonZeroU32::new(progress.counted_rejections_of(part, 0).get())?;
        Some(Returned {
            item: progress.id(),
            counted,
            limit: None,
        })
    })
}

#[cfg(test)]
mod returned_parts_tests;
#[cfg(test)]
mod returned_tests;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::decide::ladder::Trouble;
    use crate::state::PhaseKind;
    use crate::state::fixtures::{assert_refused, at, inv, member, nz, path, task, team, team_id};
    use crate::state::fixtures::{drive, list, normal, repo, round_id, run};
    use crate::state::{AnsweredVia, Crew, ItemPhase, Question, RunEnd, State};
    use crate::status::RunOutcome;

    /// The sample task and team of these tests, as the text of their IDs.
    const TASK: &str = "task-20261111-153002-k3x9";
    const TEAM: &str = "team-20261111-153001-t5m8";

    /// A state with the sample team (item 1.2 in progress, `codex-1` asking questions number 1) and the reviewer `inv-codex`.
    fn state() -> State {
        let mut state = State::new();
        let mut team = team(1);
        team.open_round(
            "round-20261111-153001-k3x9".parse().unwrap(),
            Some("1.2".parse().unwrap()),
            at(1),
        )
        .unwrap();
        team.item_mut("1.2".parse().unwrap())
            .unwrap()
            .advance(ItemPhase::InProgress {
                assignee: "codex-1".parse().unwrap(),
                branch: "agents/codex-1/item-1-2".parse().unwrap(),
            })
            .unwrap();
        let (_, mut codex) = team.crew_mut().find_mut(&task(2)).unwrap();
        codex
            .ask_question(Question::new(nz(1), path("/home/u/tasks/q-1.md"), at(30)))
            .unwrap();
        codex.transition(TaskStatus::Running).unwrap();
        codex.transition(TaskStatus::Questions).unwrap();
        state.insert_team(team).unwrap();
        state.add_reviewer(&team_id(1), member(7, inv("inv-codex"))).unwrap();
        state
    }

    // ---- the summary of a team ----------------------------------------------------------------------------------

    #[test]
    fn a_team_summary_counts_its_items_and_lists_its_crew_and_reviewers() {
        let state = state();

        let summary = TeamSummary::from(state.team(&team_id(1)).unwrap());

        assert_eq!(summary.id, team_id(1));
        assert_eq!(summary.repo.as_str(), "team-agents");
        assert_eq!(summary.created_at, at(0));
        assert_eq!(summary.merge, MergeMode::Autopilot);
        assert_eq!(
            summary.items,
            ItemCounts {
                pending: 1,
                in_progress: 1,
                in_review: 0,
                approved: 0,
                done: 1
            }
        );
        let members: Vec<(String, Role, TaskStatus, Option<u32>)> = summary
            .members
            .iter()
            .map(|m| {
                (
                    m.agent.name().to_owned(),
                    m.role,
                    m.status,
                    m.open_question.map(NonZeroU32::get),
                )
            })
            .collect();
        assert_eq!(
            members,
            [
                (String::from("inv-opus"), Role::Coordinator, TaskStatus::Queued, None),
                (String::from("codex-1"), Role::Member, TaskStatus::Questions, Some(1)),
                (String::from("worker-1"), Role::Worker, TaskStatus::Queued, None),
                (String::from("inv-codex"), Role::Reviewer, TaskStatus::Queued, None),
            ]
        );
        assert_eq!(summary.members[1].task, task(2));
    }

    #[test]
    fn the_question_of_a_member_is_open_only_until_it_is_answered() {
        let mut state = state();
        state
            .find_task_mut(&task(2))
            .unwrap()
            .1
            .answer_question(nz(1), at(40), AnsweredVia::Command, None)
            .unwrap();

        let summary = TeamSummary::from(state.team(&team_id(1)).unwrap());

        assert_eq!(summary.members[1].open_question, None);
    }

    // Rule: a round reply without `statuses` still parses; one that carries them round-trips.
    #[test]
    fn a_round_detail_without_statuses_still_parses_and_one_with_them_round_trips() {
        let state = state();
        let team = state.team(&team_id(1)).unwrap();
        let round = team.round(&"round-20261111-153001-k3x9".parse().unwrap()).unwrap();
        let plain = RoundDetail::new(team, round, Vec::new());

        // An older daemon sends no `statuses`; the field is then empty.
        let older = serde_json::to_value(&plain).unwrap();
        assert!(older.get("statuses").is_none(), "{older}");
        let parsed: RoundDetail = serde_json::from_value(older).unwrap();
        assert_eq!(parsed, plain);

        // A newer daemon sends them; they survive the round trip.
        let statuses: std::collections::BTreeMap<TaskId, TaskStatus> =
            [(task(2), TaskStatus::Questions)].into_iter().collect();
        let detailed = plain.clone().with_statuses(statuses.clone());
        let value = serde_json::to_value(&detailed).unwrap();
        assert!(value.get("statuses").is_some(), "{value}");
        let back: RoundDetail = serde_json::from_value(value).unwrap();
        assert_eq!(back, detailed);
        assert_eq!(back.statuses, statuses);
    }

    #[test]
    fn item_counts_are_looked_up_by_status() {
        let counts = ItemCounts {
            pending: 1,
            in_progress: 2,
            in_review: 3,
            approved: 4,
            done: 5,
        };

        let by_status: Vec<u32> = ItemStatus::ALL.iter().map(|&s| counts.get(s)).collect();

        assert_eq!(by_status, [1, 2, 3, 4, 5]);
        assert_eq!(ItemCounts::default().get(ItemStatus::Done), 0);
    }

    #[test]
    fn a_subscription_starts_from_the_summaries_of_its_teams() {
        let state = state();
        let summary = TeamSummary::from(state.team(&team_id(1)).unwrap());
        let reply = Reply::Subscribed {
            teams: vec![summary.clone()],
        };

        let value = serde_json::to_value(&reply).unwrap();

        assert_eq!(
            value,
            json!({"kind": "subscribed", "teams": [serde_json::to_value(&summary).unwrap()]})
        );
        assert_eq!(serde_json::from_value::<Reply>(value).unwrap(), reply);
    }

    #[test]
    fn a_team_summary_is_written_with_counts_and_members_and_reads_back() {
        let state = state();
        let summary = TeamSummary::from(state.team(&team_id(1)).unwrap());

        let value = serde_json::to_value(&summary).unwrap();

        assert_eq!(
            value["items"],
            json!({"pending": 1, "in_progress": 1, "in_review": 0, "approved": 0, "done": 1})
        );
        assert_eq!(value["members"][1]["open_question"], json!(1));
        assert!(value["members"][0].get("open_question").is_none());
        assert_eq!(
            value["members"][1]["agent"],
            json!({"tier": "normal", "name": "codex-1"})
        );
        assert_eq!(value["members"][1]["role"], json!("member"));
        assert_eq!(serde_json::from_value::<TeamSummary>(value).unwrap(), summary);
    }

    // ---- investigator activities --------------------------------------------------------------------------------

    #[test]
    fn a_team_summary_carries_what_its_investigators_did_and_reads_it_back() {
        let mut recorded = team(1);
        recorded
            .open_round(round_id(1), Some("1.2".parse().unwrap()), at(1))
            .unwrap();
        drive(&mut recorded, "1.2", PhaseKind::InReview);
        recorded.record_activities(at(21));
        let mut state = State::new();
        state.insert_team(recorded).unwrap();
        let team = state.team(&team_id(1)).unwrap();

        let summary = TeamSummary::from(team);

        assert_eq!(summary.activities, team.activities());
        assert_eq!(
            summary.activities.len(),
            1,
            "the coordinator, whose crew work is recorded"
        );
        let written = serde_json::to_value(&summary).unwrap();
        assert_eq!(written["activities"].as_array().map(Vec::len), Some(1), "{written}");
        assert_eq!(serde_json::from_value::<TeamSummary>(written).unwrap(), summary);
    }

    #[test]
    fn an_activity_read_from_a_team_summary_keeps_when_it_was_asked_and_how_it_ended() {
        let value = json!({
            "investigator": "inv-codex",
            "task": TASK,
            "rounds": ["round-20261111-153001-q1w2"],
            "request": {"kind": "first_review"},
            "asked_at": "2026-11-11T19:15:20Z",
            "outcome": {
                "status": "finished",
                "at": "2026-11-11T19:15:40Z",
                "end": {"kind": "reported"},
            },
        });

        let activity = serde_json::from_value::<crate::state::Activity>(value.clone()).unwrap();

        assert_eq!(activity.investigator().as_str(), "inv-codex");
        assert_eq!(activity.task(), &task(2));
        assert_eq!(activity.request(), &crate::state::ActivityRequest::FirstReview);
        assert_eq!(activity.asked_at(), at(20));
        assert_eq!(
            activity.outcome(),
            &crate::state::ActivityOutcome::Finished {
                at: at(40),
                end: crate::state::ActivityEnd::Reported,
            }
        );
        let mut early = value;
        early["outcome"]["at"] = json!("2026-11-11T19:15:00Z");
        assert_refused::<crate::state::Activity>(&early);
    }

    #[test]
    fn a_team_summary_without_activities_is_written_exactly_as_before() {
        let recorded = state();
        assert_ne!(recorded.team(&team_id(1)).unwrap().activities(), []);

        let mut summary = TeamSummary::from(recorded.team(&team_id(1)).unwrap());
        let with = serde_json::to_value(&summary).unwrap();
        assert!(with.get("activities").is_some(), "{with}");
        summary.activities.clear();

        let value = serde_json::to_value(&summary).unwrap();

        // A team that says nothing about its investigators writes no `activities`: the answer is that of a daemon
        // before them.
        assert!(value.get("activities").is_none(), "{value}");
    }

    #[test]
    fn the_answer_of_a_daemon_before_activities_still_reads() {
        let line = include_str!("../../tests/fixtures/protocol-v3-round-frames.jsonl")
            .lines()
            .find(|line| line.contains("\"kind\":\"teams\""))
            .expect("the fixture has an answer of teams");

        let frame = crate::protocol::Frame::from_line(line).expect("the old answer reads");

        let crate::protocol::Frame::Response(response) = frame else {
            panic!("the fixture is an answer, not an event");
        };
        let Outcome::Ok { reply } = response.result else {
            panic!("the fixture answers with a reply");
        };
        let Reply::Teams { teams } = reply else {
            panic!("the fixture answers teams: {reply:?}");
        };
        assert!(teams.iter().all(|team| team.activities.is_empty()));
    }

    // ---- the replies --------------------------------------------------------------------------------------------

    #[test]
    fn every_reply_has_its_json_and_reads_back_equal() {
        let state = state();
        let found = state.find_task(&task(2)).unwrap();
        let gate = GateResult {
            head: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
            finished_at: at(60),
            outcome: crate::state::GateOutcome::TimedOut,
            log: path("/home/u/tasks/gate.log"),
            check: None,
        };
        let cases: Vec<(Reply, serde_json::Value)> = vec![
            (
                Reply::Started {
                    team: team_id(1),
                    tasks: vec![task(1), task(2)],
                    shared: Vec::new(),
                },
                json!({"kind": "started", "team": TEAM, "tasks": ["task-20261111-153001-k3x9", TASK]}),
            ),
            (Reply::Teams { teams: vec![] }, json!({"kind": "teams", "teams": []})),
            (
                Reply::Team {
                    team: Box::new(state.team(&team_id(1)).unwrap().clone()),
                },
                json!({"kind": "team", "team": serde_json::to_value(state.team(&team_id(1)).unwrap()).unwrap()}),
            ),
            (
                Reply::Task {
                    team: team_id(1),
                    role: found.role,
                    member: Box::new(found.member.clone()),
                },
                json!({"kind": "task", "team": TEAM, "role": "member", "member": serde_json::to_value(found.member).unwrap()}),
            ),
            (
                Reply::Applied {
                    tasks: vec![task(2)],
                    entry: None,
                },
                json!({"kind": "applied", "tasks": [TASK]}),
            ),
            (
                Reply::Gate { result: gate.clone() },
                json!({"kind": "gate", "result": serde_json::to_value(&gate).unwrap()}),
            ),
            (
                Reply::Subscribed { teams: vec![] },
                json!({"kind": "subscribed", "teams": []}),
            ),
        ];
        for (reply, expected) in cases {
            let value = serde_json::to_value(&reply).unwrap();

            assert_eq!(value, expected);
            assert_eq!(serde_json::from_value::<Reply>(value).unwrap(), reply);
        }
    }

    #[test]
    fn a_recorded_gate_reply_carries_the_tree_and_the_result_and_reads_back_equal() {
        let record = GateRecord {
            tree: crate::state::GateTree::NotClean,
            result: GateResult {
                head: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
                finished_at: at(60),
                outcome: crate::state::GateOutcome::Passed,
                log: path("/home/u/tasks/gate-1.log"),
                check: None,
            },
        };
        let reply = Reply::GateRecorded { record: record.clone() };

        let value = serde_json::to_value(&reply).unwrap();

        assert_eq!(
            value,
            json!({"kind": "gate_recorded", "record": serde_json::to_value(&record).unwrap()})
        );
        assert_eq!(value["record"]["tree"], json!("not_clean"));
        assert_eq!(serde_json::from_value::<Reply>(value).unwrap(), reply);
    }

    #[test]
    fn a_reply_with_a_bad_part_is_refused() {
        for value in [
            json!({"kind": "started", "team": TASK, "tasks": []}),
            json!({"kind": "started", "team": TEAM}),
            json!({"kind": "teams"}),
            json!({"kind": "subscribed"}),
            json!({"kind": "team", "team": {}}),
            json!({"kind": "applied", "tasks": [TEAM]}),
            json!({"kind": "rebooted"}),
        ] {
            assert_refused::<Reply>(&value);
        }
    }

    #[test]
    fn a_response_is_ok_with_a_reply_or_an_error_with_a_failure() {
        let ok = Response::ok(RequestId(3), Reply::Subscribed { teams: vec![] });
        let failed = Response::error(
            RequestId(4),
            Failure {
                kind: FailureKind::NotFound,
                message: String::from("no task task-x; see agent status"),
            },
        );

        assert_eq!(ok.id, RequestId(3));
        assert_eq!(
            ok.result,
            Outcome::Ok {
                reply: Reply::Subscribed { teams: vec![] }
            }
        );
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            json!({"protocol": 3, "id": 3, "result": {"status": "ok", "reply": {"kind": "subscribed", "teams": []}}})
        );
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            json!({"protocol": 3, "id": 4, "result": {"status": "error", "error": {"kind": "not_found", "message": "no task task-x; see agent status"}}})
        );
        for response in [ok, failed] {
            let value = serde_json::to_value(&response).unwrap();
            assert_eq!(serde_json::from_value::<Response>(value).unwrap(), response);
        }
    }

    #[test]
    fn every_kind_of_failure_has_its_text() {
        for (kind, text) in [
            (FailureKind::Invalid, "invalid"),
            (FailureKind::NotFound, "not_found"),
            (FailureKind::Conflict, "conflict"),
            (FailureKind::Refused, "refused"),
            (FailureKind::Internal, "internal"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(text));
            assert_eq!(serde_json::from_value::<FailureKind>(json!(text)).unwrap(), kind);
        }
        assert_refused::<FailureKind>(&json!("oops"));
        assert_refused::<Response>(&json!({"protocol": 3, "id": 1, "result": {"status": "maybe"}}));
        assert_refused::<Response>(
            &json!({"protocol": 1, "id": 1, "result": {"status": "ok", "reply": {"kind": "subscribed", "teams": []}}}),
        );
        assert_refused::<Failure>(&json!({"kind": "invalid"}));
    }

    #[test]
    fn a_started_reply_names_the_agents_that_are_in_another_open_team() {
        let reply = Reply::Started {
            team: team_id(1),
            tasks: vec![task(2)],
            shared: vec![SharedAgent {
                agent: "codex-1".parse().unwrap(),
                team: team_id(0),
                task: task(1),
            }],
        };
        let wire = json!({
            "kind": "started",
            "team": TEAM,
            "tasks": [TASK],
            "shared": [{"agent": "codex-1", "team": "team-20261111-153000-t5m8", "task": "task-20261111-153001-k3x9"}],
        });

        assert_eq!(serde_json::to_value(&reply).unwrap(), wire);
        assert_eq!(serde_json::from_value::<Reply>(wire).unwrap(), reply);
    }

    #[test]
    fn a_started_reply_of_an_older_daemon_reads_with_no_shared_agent() {
        let wire = json!({"kind": "started", "team": TEAM, "tasks": [TASK]});

        let reply = serde_json::from_value::<Reply>(wire).unwrap();

        assert_eq!(
            reply,
            Reply::Started {
                team: team_id(1),
                tasks: vec![task(2)],
                shared: Vec::new(),
            }
        );
    }

    // ---- the no-tool reason of a failed task -------------------------------------------------

    /// A member of task 1 whose run 1 reported FAILED without a tool and was started anew once for it: the renewal is
    /// the durable marker, and run 2, the retry, is going.
    fn retried_no_tool_member() -> Member {
        let mut member = member(1, normal("claude-1"));
        member.transition(TaskStatus::Running).unwrap();
        member.begin_run(run(1), at(0), None).unwrap();
        member.note_used_tool(false).unwrap();
        member
            .end_run(
                at(1),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.renew(Trouble::NoToolCall, at(2)).unwrap();
        member.begin_run(run(2), at(3), None).unwrap();
        member
    }

    /// A state that holds `member` alone, as the daemon keeps a solo team.
    fn solo_state_of(member: Member) -> State {
        let crew = Crew::solo(member).unwrap();
        let team = Team::new(team_id(0), repo(), at(0), MergeMode::Autopilot, list(), crew);
        let mut state = State::new();
        state.insert_team(team).unwrap();
        state
    }

    /// The run that used the one retry and then reported FAILED without a tool is named on the status line.
    #[test]
    fn the_no_tool_reason_names_the_run_that_used_the_retry() {
        let mut member = retried_no_tool_member();
        member.note_used_tool(false).unwrap();
        member
            .end_run(
                at(4),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Failed).unwrap();

        assert_eq!(
            failed_reason_of(&member),
            Some("two runs ended without calling a tool".to_owned())
        );
    }

    /// A retry that called a tool and then failed is a different failure: the no-tool reason is not its reason.
    #[test]
    fn a_retry_that_used_a_tool_then_failed_is_not_named_a_no_tool_failure() {
        let mut member = retried_no_tool_member();
        member.note_used_tool(true).unwrap();
        member
            .end_run(
                at(4),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Failed).unwrap();

        assert_eq!(failed_reason_of(&member), None);
    }

    /// A later failure after the retried run succeeded is not the no-tool retry: the label names only the run that used
    /// the retry.
    #[test]
    fn a_failure_after_a_successful_retry_is_not_named_a_no_tool_failure() {
        let mut member = retried_no_tool_member();
        member.note_used_tool(false).unwrap();
        member
            .end_run(
                at(4),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        member.begin_run(run(3), at(5), None).unwrap();
        member.note_used_tool(true).unwrap();
        member
            .end_run(
                at(6),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Failed).unwrap();

        assert_eq!(failed_reason_of(&member), None);
    }

    /// A later run that again reported FAILED without a tool — while the durable marker of the old retry survives — is
    /// not the retry either: the marker alone is not the label.
    #[test]
    fn a_later_no_tool_failure_while_the_marker_survives_is_not_named() {
        let mut member = retried_no_tool_member();
        member.note_used_tool(false).unwrap();
        member
            .end_run(
                at(4),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        member.begin_run(run(3), at(5), None).unwrap();
        member.note_used_tool(false).unwrap();
        member
            .end_run(
                at(6),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Failed).unwrap();

        assert_eq!(failed_reason_of(&member), None);
    }

    /// The reason of the run that used the retry survives a restart of the daemon: the state is written and read back.
    #[test]
    fn the_no_tool_reason_survives_a_restart() {
        let mut member = retried_no_tool_member();
        member.note_used_tool(false).unwrap();
        member
            .end_run(
                at(4),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Failed).unwrap();
        let state = solo_state_of(member);
        let reloaded = State::from_json(&state.to_json().unwrap()).unwrap();
        let found = reloaded.find_task(&task(1)).unwrap();

        assert_eq!(
            failed_reason_of(found.member),
            Some("two runs ended without calling a tool".to_owned())
        );
    }

    /// A retry that used a tool stays unnamed after a restart of the daemon.
    #[test]
    fn a_tool_using_retry_stays_unnamed_after_a_restart() {
        let mut member = retried_no_tool_member();
        member.note_used_tool(true).unwrap();
        member
            .end_run(
                at(4),
                RunEnd::Reported {
                    outcome: RunOutcome::Failed,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Failed).unwrap();
        let state = solo_state_of(member);
        let reloaded = State::from_json(&state.to_json().unwrap()).unwrap();
        let found = reloaded.find_task(&task(1)).unwrap();

        assert_eq!(failed_reason_of(found.member), None);
    }
}

#[cfg(test)]
mod split_tests;

#[cfg(test)]
mod runs_elsewhere_tests;

#[cfg(test)]
mod legacy_split_tests;

#[cfg(test)]
mod executor_tests;

#[cfg(test)]
mod executor_negotiation_tests;

#[cfg(test)]
mod short_desc_tests;

#[cfg(test)]
mod described_tests;

#[cfg(test)]
mod daemon_versions_tests;

#[cfg(test)]
mod resources_tests;

#[cfg(test)]
mod drain_tests;

#[cfg(test)]
mod start_hold_tests;
