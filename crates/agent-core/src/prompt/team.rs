//! The texts of a team's life: what a member is told about its team, what wakes it, what a worker is asked, the messages
//! the harness puts on the bus for the coordinator, and the notification that a team is finished
//! (`prompts/harness/team/<name>.md`).
//!
//! They are a third catalog beside [`PromptId`](super::PromptId) and [`HarnessPrompt`](super::HarnessPrompt), with the
//! same shape — a file under [`PROMPTS_DIR`](super::PROMPTS_DIR), an [`Audience`] and the variables its text uses — and
//! its own directory, which the integration test `tests/harness_team_prompts.rs` checks against the entries.

use super::{Audience, PromptSpec};

/// Every text of a team's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TeamPrompt {
    /// Announces the new holders after a coordinator and member trade tasks.
    CoordinationShift,
    /// What a member is told when it has slept with its item unfinished and nobody wrote to it.
    MemberStuck,
    /// What a lead is told when a member slept on after it was told so.
    LeadMemberStuck,
    /// What the first run of a team's member is told about the team that publishes each item on its own: who is in it, its
    /// branch, how it talks to the others.
    ContextPerItem,
    /// What the first run of a team's member is told about the team: who is in it, its branch, how it talks to the others.
    Context,
    /// A member asks its coordinator to submit a split proposal.
    SplitRequested,
    /// What the coordinator and the member of an item are told when the harness approves its split by itself.
    SplitApproved,
    /// The split proposal notice-question text.
    NoticeSplitQuestion,
    /// Human instructions for staffing waits that must not use lower-tier agents.
    NoticeTierQuestion,
    /// One item and the capability it is waiting for.
    TierWaiting,
    /// The split proposal correction text.
    SplitCorrection,
    /// What a coordinator is told when the `SPLIT:` it ended with names an item that is split already.
    SplitRefusedAlready,
    /// What a coordinator is told when the `SPLIT:` it ended with names no item of the team.
    SplitRefusedUnknown,
    /// What a coordinator is told when the `SPLIT:` it ended with names an item that has no open working round.
    SplitRefusedNotWorking,
    /// What a coordinator is told when the `SPLIT:` it ended with names an item whose pull request is open.
    SplitRefusedInReview,
    /// The split proposal limit text.
    SplitLimit,
    /// The split proposal count text.
    SplitCount,
    /// The split proposal deliverable text.
    SplitDeliverable,
    /// The split proposal title text.
    SplitTitle,
    /// The split proposal duplicate text.
    SplitDuplicate,
    /// The split proposal unknown text.
    SplitUnknown,
    /// The split proposal first text.
    SplitFirst,
    /// The split proposal cycle text.
    SplitCycle,
    /// The split proposal checks text.
    SplitChecks,
    /// The split proposal unreadable text.
    SplitUnreadable,
    /// The independent deliverable and checks of the active split part.
    Part,
    /// What a member that already has a session is told when it is given its next item, in a team that publishes each item
    /// on its own.
    AssignmentPerItem,
    /// What a member that already has a session is told when it is given its next item.
    Assignment,
    /// The selected member meets the minimum capability.
    TierMember,
    /// The coordinator is the only fitting participant in the crew.
    TierCoordinator,
    /// What a member whose sleep a message ended is told.
    Wake,
    /// The answer of an investigation delivered to the requester on the bus.
    InvestigationAnswer,
    /// A failed investigation and the requester's next steps.
    InvestigationFailed,
    /// What a worker is told when it is given a request of a member.
    Delegation,
    /// What a worker is told, after the delegation, when the request was given to another worker before and that result was
    /// wrong, including a declared FAILED or QUESTIONS ending.
    DelegationAgain,
    /// The message to the coordinator that a member is done with an item, in a team that publishes each item on its own.
    MemberFinishedPerItem,
    /// The message to the coordinator that a member is done with an item.
    MemberFinished,
    /// The message to the coordinator that a member is done, in a team that publishes each item on its own and whose
    /// task list has no items.
    MemberFinishedPlainPerItem,
    /// The message to the coordinator that a member is done, in a team whose task list has no items.
    MemberFinishedPlain,
    /// The message to the coordinator that a member failed.
    MemberFailed,
    /// The message to the coordinator that a member failed while holding an item.
    MemberFailedItem,
    /// A failed member whose run did not report FAILED.
    MemberRunFailed,
    /// A failed item holder whose run did not report FAILED.
    MemberRunFailedItem,
    /// The watchdog ended an inactive member run.
    MemberRunHung,
    /// The account quota ended a member run.
    MemberRunQuota,
    /// The provider rate-limited a member run.
    MemberRunRateLimited,
    /// The human stopped a member run.
    MemberRunStopped,
    /// The status actually reported by a failed member.
    MemberRunReported,
    /// A member run ended without a status.
    MemberRunNoStatus,
    /// A member run exhausted its turn budget.
    MemberRunTurnLimit,
    /// The message to the coordinator that a member ended its turn without a status line.
    MemberNoStatus,
    /// The message to the coordinator that a member ended its turn without a status line while holding an item.
    MemberNoStatusItem,
    /// The message to the coordinator that the human answered its member's questions (`member`, `task`, `number`, `answers`).
    MemberAnswered,
    /// The message to the lead that the work of a member whose new session went bad too, and which no other agent can
    /// take over, is its own now.
    LeadTakesWork,
    /// The message to a member that the worker finished its request.
    HelperResult,
    /// The reminder put on the bus for a run that holds many uncommitted lines and has made no commit for a while.
    CommitRemind,
    /// The reminder put on the bus for a session whose context reached a share of its bound.
    ContextRemind,
    /// What a run is told when it is resumed after the harness cut it for ignoring the reminder to commit.
    CommitOrder,
    /// The message to a member that the worker failed its request.
    HelperFailed,
    /// How a worker's run that failed a request ended: with `STATUS: FAILED`.
    WorkerFailed,
    /// How a worker's run that failed a request ended: with nothing a requester can use, or questions that cannot be
    /// used.
    WorkerNoResult,
    /// How a worker's run that failed a request ended: without a status line, at a provider's limit it cannot wait for,
    /// or it could not run.
    WorkerNoStatus,
    /// How a worker's run that failed a request ended: the human stopped it.
    WorkerStopped,
    /// How a worker's run that failed a request ended: the watchdog gave up on it.
    WorkerHung,
    /// The message to a member that a worker's result serves its step and was brought to its branch.
    WorkerResultBrought,
    /// The message to a member that a worker's commit does not apply to its branch, with the files in conflict.
    WorkerResultConflict,
    /// The message to a member naming the retry worker and why the previous result or declared ending failed.
    WorkerGivenAgain,
    /// The message to a member that no result serves its step, which it does itself.
    WorkerStepReturned,
    /// The message to a member that the one result of its request does not serve its step, which it does itself.
    WorkerStepReturnedOnce,
    /// The step returned after bounded attempts supplied no result.
    WorkerInterruptedReturned,
    /// The request returned to its requester because no worker of the pool took it in time.
    WorkerWaitReturned,
    /// Tells a holder which plan step the harness gave to a worker.
    WorkerStepGiven,
    /// Tells a holder why a marked step is permanently theirs again.
    WorkerStepBack,
    /// The coordinator is told that an observed unmerged close returned an item to its member.
    DeliveryClosed,
    /// The bus tells the team who holds an item now after a busy agent's waiting task was handed over.
    ItemHandedOver,
    /// The notification that a team finished its work.
    NoticeTeamDone,
    /// The notification that a team waits for a failed `before_task_starts` check before it starts.
    NoticeStartWaits,
    /// The notification that a `before_task_closes` check failed on a finished team.
    NoticeAcceptanceFailed,
    /// The notification that a failed `before_task_closes` check started a follow-up team, before the source team's
    /// done notice.
    NoticeFollowUpStarted,
    /// The question to the lead's human about failed `before_task_closes` checks: run them again or accept the team.
    NoticeAcceptanceQuestion,
    /// The notice to the human that a supervisor allowed changes the checks found, and which subjects it allowed.
    NoticeSupervisorAllowed,
    /// The question to the lead's human about failed `after_pr_merged` checks of a merged pull request: run them again,
    /// do nothing, or start a follow-up team with the text written after `c)`.
    NoticeAfterMergeQuestion,
    /// The question to the lead's human when a merged item's `Produces:` task list is offered to start as a new team.
    NoticeProducedListQuestion,
    /// The notification that a failed `after_pr_merged` check with `on_fail = "follow_up_task"` started a follow-up team
    /// for a merged pull request; the source team is not changed.
    NoticeAfterMergeFollowUpStarted,
    /// The notification that a failed `after_pr_merged` check could not start its follow-up team while its question is
    /// still open: the refusal is told again with the answer.
    NoticeAfterMergeFollowUpRefused,
    /// The notification that a failed `after_pr_merged` check could not start its follow-up team and its question was
    /// already answered, so it is not asked again: the refusal is kept with that question.
    NoticeAfterMergeFollowUpRefusedSettled,
    /// The message telling the original solo agent that its task now coordinates a team.
    SoloBecameTeam,
    /// The message to a member that it is given a share of an item's work to answer, in a file it writes.
    ShareGiven,
    /// The message to the holder of an item that a member does one of its shares.
    ShareTaken,
    /// The reminder to a member that holds a share and has not answered it after one period.
    ShareRemind,
    /// The message to the holder of an item that a share it had given out comes back to it.
    ShareReturned,
    /// The message to a member that held a share which is taken back: the share is no longer needed.
    ShareReturnedMember,
    /// The message to the holder of an item, or to the coordinator when no one holds it, with the answer of a share.
    ShareAnswer,
    /// The message to a member whose answer of a share has no file, or an empty one: it is asked to write the file.
    ShareNoFile,
    /// The message to a per-item coordinator that holds no item and has unpublished commits on its branch: its commits
    /// reach no pull request, and it must hold an item or hand the commits to the item's holder.
    CoordinatorWorkUnpublished,
    /// The message to a member or coordinator whose gate ended after its run did.
    GateEndedAfterRun,
    /// The request a worker gets to read the log of a failed gate that ended after its member's run, and to report the
    /// failures (`task`, `head`, `log`).
    GateTriageRequest,
    /// The message to a member whose failed gate is given to a worker to read: it waits for the worker's report
    /// (`head`, `log`, `request`).
    GateEndedTriage,
    /// The request a worker gets to check a round's diff against the repository's checklist before the review: it
    /// answers with the flags only (`title`, `checklist`, `base`, `head`).
    ReviewChecklistRequest,
    /// The message to the lead with the worker's checklist report, before its round goes to the review
    /// (`title`, `report`).
    ReviewChecklistReport,
    /// The request a worker gets to judge a stage check against its checklist: it answers `PASS` or
    /// `FAIL: <one-line reason>` on its first line (`check`, `stage`, `commit`, `checklist`).
    StageCheckRequest,
}

impl TeamPrompt {
    /// Every text of the catalog.
    pub const ALL: &'static [Self] = &[
        Self::CoordinationShift,
        Self::MemberStuck,
        Self::LeadMemberStuck,
        Self::DeliveryClosed,
        Self::ItemHandedOver,
        Self::ContextPerItem,
        Self::Context,
        Self::SplitRequested,
        Self::SplitApproved,
        Self::NoticeSplitQuestion,
        Self::NoticeTierQuestion,
        Self::TierWaiting,
        Self::SplitCorrection,
        Self::SplitRefusedAlready,
        Self::SplitRefusedUnknown,
        Self::SplitRefusedNotWorking,
        Self::SplitRefusedInReview,
        Self::SplitLimit,
        Self::SplitCount,
        Self::SplitDeliverable,
        Self::SplitTitle,
        Self::SplitDuplicate,
        Self::SplitUnknown,
        Self::SplitFirst,
        Self::SplitCycle,
        Self::SplitChecks,
        Self::SplitUnreadable,
        Self::Part,
        Self::AssignmentPerItem,
        Self::Assignment,
        Self::TierMember,
        Self::TierCoordinator,
        Self::Wake,
        Self::InvestigationAnswer,
        Self::InvestigationFailed,
        Self::Delegation,
        Self::DelegationAgain,
        Self::MemberFinishedPerItem,
        Self::MemberFinished,
        Self::MemberFinishedPlainPerItem,
        Self::MemberFinishedPlain,
        Self::MemberFailed,
        Self::MemberFailedItem,
        Self::MemberNoStatus,
        Self::MemberRunFailed,
        Self::MemberRunFailedItem,
        Self::MemberRunHung,
        Self::MemberRunQuota,
        Self::MemberRunRateLimited,
        Self::MemberRunStopped,
        Self::MemberRunReported,
        Self::MemberRunNoStatus,
        Self::MemberRunTurnLimit,
        Self::MemberNoStatusItem,
        Self::MemberAnswered,
        Self::LeadTakesWork,
        Self::HelperResult,
        Self::CommitRemind,
        Self::ContextRemind,
        Self::CommitOrder,
        Self::HelperFailed,
        Self::WorkerFailed,
        Self::WorkerNoResult,
        Self::WorkerNoStatus,
        Self::WorkerStopped,
        Self::WorkerHung,
        Self::WorkerResultBrought,
        Self::WorkerResultConflict,
        Self::WorkerGivenAgain,
        Self::WorkerStepReturned,
        Self::WorkerStepReturnedOnce,
        Self::WorkerInterruptedReturned,
        Self::WorkerWaitReturned,
        Self::WorkerStepGiven,
        Self::WorkerStepBack,
        Self::NoticeTeamDone,
        Self::NoticeStartWaits,
        Self::NoticeAcceptanceFailed,
        Self::NoticeFollowUpStarted,
        Self::NoticeAcceptanceQuestion,
        Self::NoticeSupervisorAllowed,
        Self::NoticeAfterMergeQuestion,
        Self::NoticeProducedListQuestion,
        Self::NoticeAfterMergeFollowUpStarted,
        Self::NoticeAfterMergeFollowUpRefused,
        Self::NoticeAfterMergeFollowUpRefusedSettled,
        Self::SoloBecameTeam,
        Self::ShareGiven,
        Self::ShareTaken,
        Self::ShareRemind,
        Self::ShareReturned,
        Self::ShareReturnedMember,
        Self::ShareAnswer,
        Self::ShareNoFile,
        Self::CoordinatorWorkUnpublished,
        Self::GateEndedAfterRun,
        Self::GateTriageRequest,
        Self::GateEndedTriage,
        Self::ReviewChecklistRequest,
        Self::ReviewChecklistReport,
        Self::StageCheckRequest,
    ];

    /// Where the text is, who reads it and which variables it uses.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per catalog entry: the entry and its spec stay side by side"
    )]
    pub const fn spec(self) -> PromptSpec {
        match self {
            Self::MemberStuck => PromptSpec::new(
                "harness/team/bus-member-stuck.md",
                Audience::Model,
                &["item", "minutes", "tasks"],
            ),
            Self::LeadMemberStuck => PromptSpec::new(
                "harness/team/bus-lead-member-stuck.md",
                Audience::Model,
                &["member", "item", "minutes", "tasks"],
            ),
            Self::SplitRequested => split_requested_spec(),
            Self::SplitApproved => split_approved_spec(),
            Self::NoticeSplitQuestion => split_question_spec(),
            Self::NoticeTierQuestion => tier_question_spec(),
            Self::TierWaiting => PromptSpec::new("harness/team/tier-waiting.md", Audience::Model, &["item", "tier"]),
            Self::SplitCorrection => {
                PromptSpec::new("harness/team/split-correction.md", Audience::Model, &["item", "reason"])
            }

            Self::SplitRefusedAlready => refused_already_spec(),
            Self::SplitRefusedUnknown => refused_unknown_spec(),
            Self::SplitRefusedNotWorking => refused_not_working_spec(),
            Self::SplitRefusedInReview => refused_in_review_spec(),

            Self::SplitLimit => PromptSpec::new(
                "harness/team/split-limit.md",
                Audience::Model,
                &["part", "amount", "unit", "limit"],
            ),

            Self::SplitCount => PromptSpec::new("harness/team/split-count.md", Audience::Model, &["count"]),

            Self::SplitDeliverable => PromptSpec::new("harness/team/split-deliverable.md", Audience::Model, &["part"]),

            Self::SplitTitle => PromptSpec::new("harness/team/split-title.md", Audience::Model, &["part"]),

            Self::SplitDuplicate => PromptSpec::new(
                "harness/team/split-duplicate.md",
                Audience::Model,
                &["part", "dependency"],
            ),

            Self::SplitUnknown => PromptSpec::new(
                "harness/team/split-unknown.md",
                Audience::Model,
                &["part", "dependency"],
            ),

            Self::SplitFirst => PromptSpec::new("harness/team/split-first.md", Audience::Model, &["part"]),

            Self::SplitCycle => PromptSpec::new("harness/team/split-cycle.md", Audience::Model, &["part"]),

            Self::SplitChecks => PromptSpec::new("harness/team/split-checks.md", Audience::Model, &["part"]),

            Self::SplitUnreadable => PromptSpec::new("harness/team/split-unreadable.md", Audience::Model, &["part"]),

            Self::CoordinationShift => PromptSpec::new(
                "harness/team/coordination-shift.md",
                Audience::Model,
                &["new_holder", "coordinator_task", "old_holder", "member_task"],
            ),
            Self::DeliveryClosed => {
                PromptSpec::new("harness/team/bus-delivery-closed.md", Audience::Model, &["item", "pr"])
            }
            Self::ItemHandedOver => PromptSpec::new(
                "harness/team/bus-item-handed-over.md",
                Audience::Model,
                &["item", "from", "to", "task", "branch"],
            ),
            Self::Part => part_spec(),
            Self::ContextPerItem => PromptSpec::new(
                "harness/team/context-per-item.md",
                Audience::Model,
                &["team", "coordinator", "members", "workers", "branch", "base"],
            ),
            Self::Context => PromptSpec::new(
                "harness/team/context.md",
                Audience::Model,
                &["team", "coordinator", "members", "workers", "branch", "base"],
            ),
            Self::AssignmentPerItem => PromptSpec::new(
                "harness/team/assignment-per-item.md",
                Audience::Model,
                &["item_id", "branch", "base"],
            ),
            Self::Assignment => PromptSpec::new(
                "harness/team/assignment.md",
                Audience::Model,
                &["item_id", "branch", "base"],
            ),
            Self::TierMember => tier_spec("harness/team/tier-member.md"),
            Self::TierCoordinator => tier_spec("harness/team/tier-coordinator.md"),
            Self::Wake => PromptSpec::new("harness/team/wake.md", Audience::Model, &["team"]),
            Self::InvestigationAnswer => PromptSpec::new(
                "harness/team/investigation-answer.md",
                Audience::Model,
                &["investigation_id", "investigator", "file", "answer"],
            ),
            Self::InvestigationFailed => PromptSpec::new(
                "harness/team/investigation-failed.md",
                Audience::Model,
                &["investigation_id", "reason"],
            ),
            Self::Delegation => delegation_spec(),
            Self::MemberFinishedPerItem => PromptSpec::new(
                "harness/team/bus-member-finished-per-item.md",
                Audience::Model,
                &["member", "item", "branch"],
            ),
            Self::MemberFinished => PromptSpec::new(
                "harness/team/bus-member-finished.md",
                Audience::Model,
                &["member", "item", "branch"],
            ),
            Self::MemberFinishedPlainPerItem => PromptSpec::new(
                "harness/team/bus-member-finished-plain-per-item.md",
                Audience::Model,
                &["member", "branch"],
            ),
            Self::MemberFinishedPlain => PromptSpec::new(
                "harness/team/bus-member-finished-plain.md",
                Audience::Model,
                &["member", "branch"],
            ),
            Self::MemberFailed => PromptSpec::new(
                "harness/team/bus-member-failed.md",
                Audience::Model,
                &["member", "message"],
            ),
            Self::MemberFailedItem => PromptSpec::new(
                "harness/team/bus-member-failed-item.md",
                Audience::Model,
                &["member", "item", "branch", "message"],
            ),
            Self::MemberRunFailed => PromptSpec::new(
                "harness/team/bus-member-run-failed.md",
                Audience::Model,
                &["member", "reason", "message"],
            ),
            Self::MemberRunFailedItem => PromptSpec::new(
                "harness/team/bus-member-run-failed-item.md",
                Audience::Model,
                &["member", "item", "branch", "reason", "message"],
            ),
            Self::MemberRunHung => PromptSpec::new("harness/team/member-run-hung.md", Audience::Model, &[]),
            Self::MemberRunQuota => PromptSpec::new("harness/team/member-run-quota.md", Audience::Model, &[]),
            Self::MemberRunRateLimited => {
                PromptSpec::new("harness/team/member-run-rate-limited.md", Audience::Model, &[])
            }
            Self::MemberRunStopped => PromptSpec::new("harness/team/member-run-stopped.md", Audience::Model, &[]),
            Self::MemberRunReported => {
                PromptSpec::new("harness/team/member-run-reported.md", Audience::Model, &["outcome"])
            }
            Self::MemberRunNoStatus => PromptSpec::new("harness/team/member-run-no-status.md", Audience::Model, &[]),
            Self::MemberRunTurnLimit => PromptSpec::new("harness/team/member-run-turn-limit.md", Audience::Model, &[]),
            Self::MemberNoStatus => {
                PromptSpec::new("harness/team/bus-member-no-status.md", Audience::Model, &["member"])
            }
            Self::MemberNoStatusItem => PromptSpec::new(
                "harness/team/bus-member-no-status-item.md",
                Audience::Model,
                &["member", "item", "branch"],
            ),
            Self::MemberAnswered => PromptSpec::new(
                "harness/team/bus-member-answered.md",
                Audience::Model,
                &["member", "task", "number", "answers"],
            ),
            Self::LeadTakesWork => lead_takes_work_spec(),
            Self::HelperResult => PromptSpec::new(
                "harness/team/bus-helper-result.md",
                Audience::Model,
                &["worker", "request_id", "summary"],
            ),
            Self::CommitRemind => {
                PromptSpec::new("harness/team/commit-remind.md", Audience::Model, &["lines", "minutes"])
            }
            Self::ContextRemind => PromptSpec::new(
                "harness/team/context-remind.md",
                Audience::Model,
                &["context", "bound", "percent"],
            ),
            Self::CommitOrder => {
                PromptSpec::new("harness/team/commit-order.md", Audience::Model, &["lines", "minutes"])
            }
            Self::HelperFailed => PromptSpec::new(
                "harness/team/bus-helper-failed.md",
                Audience::Model,
                &["worker", "request_id", "reason"],
            ),
            Self::WorkerFailed => PromptSpec::new("harness/team/worker-failed.md", Audience::Model, &[]),
            Self::WorkerNoResult => PromptSpec::new("harness/team/worker-no-result.md", Audience::Model, &[]),
            Self::WorkerNoStatus => PromptSpec::new("harness/team/worker-no-status.md", Audience::Model, &[]),
            Self::WorkerStopped => PromptSpec::new("harness/team/worker-stopped.md", Audience::Model, &[]),
            Self::WorkerHung => PromptSpec::new("harness/team/worker-hung.md", Audience::Model, &[]),
            Self::WorkerResultBrought => brought_result_spec(),
            Self::WorkerResultConflict => conflict_result_spec(),
            Self::DelegationAgain => PromptSpec::new(
                "harness/team/delegation-again.md",
                Audience::Model,
                &["previous_worker", "reason"],
            ),
            Self::WorkerGivenAgain => given_again_spec(),
            Self::WorkerStepReturned => step_returned_spec(),
            Self::WorkerStepReturnedOnce => PromptSpec::new(
                "harness/team/worker-step-returned-once.md",
                Audience::Model,
                &["request_id", "step", "reasons"],
            ),
            Self::WorkerInterruptedReturned => PromptSpec::new(
                "harness/team/worker-interrupted-returned.md",
                Audience::Model,
                &["request_id", "worker", "step", "causes"],
            ),
            Self::WorkerStepBack => {
                PromptSpec::new("harness/team/worker-step-back.md", Audience::Model, &["step", "why"])
            }
            Self::WorkerStepGiven => PromptSpec::new(
                "harness/team/worker-step-given.md",
                Audience::Model,
                &["step", "request", "files"],
            ),
            Self::WorkerWaitReturned => PromptSpec::new(
                "harness/team/worker-wait-returned.md",
                Audience::Model,
                &["request", "step", "minutes"],
            ),
            Self::NoticeTeamDone => PromptSpec::new(
                "harness/team/notice-team-done.md",
                Audience::Human,
                &["team", "repo", "items"],
            ),
            Self::NoticeStartWaits => PromptSpec::new(
                "harness/team/notice-start-waits.md",
                Audience::Human,
                &["team", "check", "outcome", "commit", "minutes", "log"],
            ),
            Self::NoticeAcceptanceFailed => PromptSpec::new(
                "harness/team/notice-acceptance-failed.md",
                Audience::Human,
                &["check", "team", "outcome", "commit", "log"],
            ),
            Self::NoticeFollowUpStarted => PromptSpec::new(
                "harness/team/notice-follow-up-started.md",
                Audience::Human,
                &["team", "check", "source", "stage", "outcome", "commit", "list"],
            ),
            Self::NoticeAcceptanceQuestion => PromptSpec::new(
                "harness/team/acceptance-question.md",
                Audience::Human,
                &["task", "team", "commit", "checks"],
            ),
            Self::NoticeSupervisorAllowed => PromptSpec::new(
                "harness/team/notice-supervisor-allowed.md",
                Audience::Human,
                &["supervisor", "subjects", "round", "item"],
            ),
            Self::NoticeAfterMergeQuestion => PromptSpec::new(
                "harness/team/after-merge-question.md",
                Audience::Human,
                &["task", "team", "pr", "commit", "checks"],
            ),
            Self::NoticeProducedListQuestion => PromptSpec::new(
                "harness/team/produced-list-question.md",
                Audience::Human,
                &[
                    "task",
                    "team",
                    "item",
                    "pr",
                    "path",
                    "details",
                    "options",
                    "recommended",
                ],
            ),
            Self::NoticeAfterMergeFollowUpStarted => PromptSpec::new(
                "harness/team/notice-after-merge-follow-up-started.md",
                Audience::Human,
                &["team", "check", "source", "pr", "commit", "list"],
            ),
            Self::NoticeAfterMergeFollowUpRefused => PromptSpec::new(
                "harness/team/notice-after-merge-follow-up-refused.md",
                Audience::Human,
                &["team", "check", "pr", "commit", "refusal"],
            ),
            Self::NoticeAfterMergeFollowUpRefusedSettled => PromptSpec::new(
                "harness/team/notice-after-merge-follow-up-refused-settled.md",
                Audience::Human,
                &["team", "check", "pr", "commit", "refusal"],
            ),
            Self::SoloBecameTeam => PromptSpec::new(
                "harness/team/bus-solo-became-team.md",
                Audience::Model,
                &["agent", "tier", "task", "member_task"],
            ),
            Self::ShareGiven => PromptSpec::new(
                "harness/team/share-given.md",
                Audience::Model,
                &["share", "item", "text", "holder", "file"],
            ),
            Self::ShareTaken => PromptSpec::new("harness/team/share-taken.md", Audience::Model, &["share", "member"]),
            Self::ShareRemind => PromptSpec::new("harness/team/share-remind.md", Audience::Model, &["share", "file"]),
            Self::ShareReturned => PromptSpec::new(
                "harness/team/share-returned.md",
                Audience::Model,
                &["share", "text", "why"],
            ),
            Self::ShareReturnedMember => PromptSpec::new(
                "harness/team/share-returned-member.md",
                Audience::Model,
                &["share", "why"],
            ),
            Self::ShareAnswer => PromptSpec::new(
                "harness/team/share-answer.md",
                Audience::Model,
                &["share", "member", "path", "answer"],
            ),
            Self::ShareNoFile => PromptSpec::new("harness/team/share-no-file.md", Audience::Model, &["share", "file"]),
            Self::CoordinatorWorkUnpublished => PromptSpec::new(
                "harness/team/coordinator-work-unpublished.md",
                Audience::Model,
                &["task", "team", "ahead", "items"],
            ),
            Self::GateEndedAfterRun => PromptSpec::new(
                "harness/team/gate-ended-after-run.md",
                Audience::Model,
                &["outcome", "head", "log"],
            ),
            Self::GateTriageRequest => PromptSpec::new(
                "harness/team/gate-triage-request.md",
                Audience::Model,
                &["task", "head", "log"],
            ),
            Self::GateEndedTriage => PromptSpec::new(
                "harness/team/gate-ended-triage.md",
                Audience::Model,
                &["head", "log", "request"],
            ),
            Self::ReviewChecklistRequest => PromptSpec::new(
                "harness/team/review-checklist-request.md",
                Audience::Model,
                &["title", "checklist", "base", "head"],
            ),
            Self::ReviewChecklistReport => PromptSpec::new(
                "harness/team/review-checklist-report.md",
                Audience::Model,
                &["title", "report"],
            ),
            Self::StageCheckRequest => PromptSpec::new(
                "harness/team/stage-check-request.md",
                Audience::Model,
                &["check", "stage", "commit", "checklist"],
            ),
        }
    }
}

/// The text of a result a worker's check let through and that the harness brought to the requester's branch.
const fn brought_result_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/worker-result-brought.md",
        Audience::Model,
        &["worker", "step", "commit", "files", "tail"],
    )
}

/// The text of a worker's commit that does not apply to the requester's branch.
const fn conflict_result_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/worker-result-conflict.md",
        Audience::Model,
        &["worker", "step", "commit", "files"],
    )
}

/// The text of a request given once more to another worker, with the reason the first result did not serve.
const fn given_again_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/worker-given-again.md",
        Audience::Model,
        &["worker", "request_id", "reason", "next"],
    )
}

/// The text of a step returned to the requester with every reason its results did not serve.
const fn step_returned_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/worker-step-returned.md",
        Audience::Model,
        &["request_id", "step", "reasons"],
    )
}

/// The delegation form and its complete set of model inputs.
const fn delegation_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/delegation.md",
        Audience::Model,
        &[
            "requester",
            "request_id",
            "requester_worktree",
            "requester_branch",
            "request",
            "context",
        ],
    )
}

/// The message to the lead that the work of a member is its own now.
const fn lead_takes_work_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/bus-lead-takes-work.md",
        Audience::Model,
        &["member", "task", "branch", "worktree"],
    )
}

/// Catalog variables for the member-to-coordinator request.
const fn split_requested_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/split-requested.md",
        Audience::Model,
        &["member", "item", "task"],
    )
}

/// Catalog variables for the notice that the harness approved a split by itself.
const fn split_approved_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/split-approved.md",
        Audience::Model,
        &["item", "parts", "first", "member"],
    )
}

/// Catalog variables for the harness-created human question.
const fn split_question_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/notice-split-question.md",
        Audience::Human,
        &["task", "item", "reason", "proposal", "example"],
    )
}

/// The capability explanation has the same inputs for a member and coordinator.
const fn tier_spec(path: &'static str) -> PromptSpec {
    PromptSpec::new(path, Audience::Model, &["required", "agent", "tier"])
}

/// The question about staffing without weakening a capability requirement.
const fn tier_question_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/notice-tier-question.md",
        Audience::Human,
        &["task", "waiting"],
    )
}

/// The independently deliverable part and its previously merged dependencies.
const fn part_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/team/part.md",
        Audience::Model,
        &["part", "title", "delivers", "checks", "previous"],
    )
}

/// The text that tells a coordinator its `SPLIT:` line names an item that is split already.
const fn refused_already_spec() -> PromptSpec {
    PromptSpec::new("harness/team/split-refused-already.md", Audience::Model, &["item"])
}

/// The text that tells a coordinator its `SPLIT:` line names no item of the team.
const fn refused_unknown_spec() -> PromptSpec {
    PromptSpec::new("harness/team/split-refused-unknown.md", Audience::Model, &["text"])
}

/// The text that tells a coordinator its `SPLIT:` line names an item that has no open working round.
const fn refused_not_working_spec() -> PromptSpec {
    PromptSpec::new("harness/team/split-refused-not-working.md", Audience::Model, &["item"])
}

/// The text that tells a coordinator its `SPLIT:` line names an item whose pull request is open.
const fn refused_in_review_spec() -> PromptSpec {
    PromptSpec::new("harness/team/split-refused-in-review.md", Audience::Model, &["item"])
}
