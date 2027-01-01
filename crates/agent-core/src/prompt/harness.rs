//! The texts the harness itself composes: the run prompts and the notifications (`prompts/harness/<module>/<name>.md`).
//!
//! They are a second catalog beside [`PromptId`](super::PromptId): that one lists the rule files that a layout of the
//! repository pins, this one the texts of the daemon, which grow with its features. An entry has the same shape — a file
//! under [`PROMPTS_DIR`](super::PROMPTS_DIR), an [`Audience`] and the variables its text uses — and the integration test
//! `tests/harness_prompt_catalog.rs` checks every entry against its file.

use super::{Audience, PromptSpec};

/// Every text the harness composes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HarnessPrompt {
    /// The working context every run starts with: who the agent is, where it works, how a turn ends and how it asks the human.
    Context,
    /// How a run that has Serena finds code with it: a symbol through its language server, and `grep` only for text.
    Serena,
    /// The reminder of a run with Serena that searches code without it, with the count of those searches.
    SerenaRemind,
    /// What a sandboxed run with a worktree is told about the git refs: what the harness fetched before it, and which
    /// commands fail in the sandbox.
    Sandbox,
    /// The canonical executable grants of a strict reader run.
    StrictPrograms,
    /// The role of the only agent of a task.
    RoleSolo,
    /// Findings from other agents on paths the run touches.
    Findings,
    /// The role of the coordinator of a team that publishes each item on its own.
    RoleCoordinatorPerItem,
    /// The role of the coordinator of a team.
    RoleCoordinator,
    /// The role of a member of a team that publishes each item on its own.
    RoleMemberPerItem,
    /// The role of a member of a team.
    RoleMember,
    /// The role of a worker.
    RoleWorker,
    /// The role of a reviewer of a pull request.
    RoleReviewer,
    /// An investigation request given to an investigator, `harness/run/role-investigation.md`.
    InvestigationRequest,
    /// A coordinator asks for a complete split proposal for one item.
    InvestigationSplit,
    /// A coordinator asks for a local resolution of a pull request conflict.
    InvestigationConflict,
    /// The brief of the task list: the text before its first feature.
    Brief,
    /// The item an agent is given: its number, title and description.
    Item,
    /// The expected result of an item, for an item that has one.
    ItemExpected,
    /// The checks of an item, for an item that has them.
    ItemChecks,
    /// What comes before the items of a team that publishes each item on its own, for its coordinator.
    TeamItemsPerItem,
    /// What comes before the items of a team, for its coordinator.
    TeamItems,
    /// An item of the team a coordinator leads: its number, title, description and who has it.
    TeamItem,
    /// The last checkpoint of an agent, for a run that has one.
    Checkpoint,
    /// One checkpoint of a round told against the requirements of its item: what is to be done, what is done, what is left.
    CheckpointState,
    /// What a run resumed after the watchdog killed it is told.
    ResumeHang,
    /// What a run resumed after a restart of the harness is told.
    ResumeRestart,
    /// What a run resumed after a provider's limit is told.
    ResumeLimit,
    /// Continue a session after its turn budget ran out.
    ResumeTurnLimit,
    /// Continue a session after the run ended without a STATUS: line.
    ResumeNoStatus,
    /// Continue a session after the run reported its work in a previous message.
    ResumeReported,
    /// The note a run that was retried after it reported `STATUS: FAILED` without calling a tool is told.
    NoToolCall,
    /// The briefing of a task started in a new session after its runs went bad.
    Briefing,
    /// What the runs of a member's task left, as its lead is told when the work is its own, in a team that publishes each
    /// item on its own: the briefing without the task's prompt.
    LeadBriefingPerItem,
    /// What the runs of a member's task left, as its lead is told when the work is its own: the briefing without the
    /// task's prompt.
    LeadBriefing,
    /// The section a lead's briefing of a member's work ends with: what the member's last run said at its end, so that the
    /// lead reads the best account of where the work stands.
    LeadBriefingLastMessage,
    /// The section a lead's briefing of a member's work holds when the member's round has a checkpoint: where the work
    /// stands, with what is done and what is left per requirement.
    LeadBriefingCheckpoint,
    /// What a worker that takes over a request is told besides the request: where the worker before it left the work, from
    /// its last checkpoint.
    BriefingWorker,
    /// What a reviewer that takes over a review is told: the findings the reviewer before it had written, from its last
    /// checkpoint.
    BriefingReview,
    /// What an investigator that tries an investigation again is told: what the first one left in its worktree, from its
    /// last checkpoint.
    BriefingInvestigation,
    /// The paragraph that names a reviewer's findings file, appended to the request of a review.
    ReviewFindingsFile,
    /// The paragraph a briefing opens with when its session outgrew its agent's bound: why the session is new, with the
    /// context in tokens that ended the old one.
    BriefingContext,
    /// The paragraph a briefing opens with when its session was replaced on a size nobody could read: it may have outgrown its
    /// bound.
    BriefingContextUnknown,
    /// The section a briefing of a new session ends with: the agent's last final message of the session before, whole (read
    /// from the run's outcome file).
    BriefingLastMessage,
    /// The same section for a message read from the history, which may be cut: its heading does not say whole.
    BriefingLastMessageHistory,
    /// The note after the last message of the session before when the history cut it at its limit: the run wrote no outcome
    /// file that holds it whole.
    BriefingMessageCut,
    /// The note of a briefing whose list of unread messages leaves older ones out.
    BriefingMessagesLeftOut,
    /// The line of the briefing's list of reasons that tells the account of the task's agent changed, which a session
    /// belongs to.
    BriefingAccountChanged,
    /// The note an investigator's prompt ends with when the account of its agent changed: its new session did not resume
    /// the one before. An investigator works for no round, so it has no briefing of the kind of [`Self::Briefing`].
    BriefingInvestigationAccountChanged,
    /// The plan the session before saved in the worktree of an investigator, told to its new session after the note of
    /// [`Self::BriefingInvestigationAccountChanged`]; `{{plan}}` is the plan as its file keeps it.
    BriefingInvestigationPlan,
    /// The note that older runs of the task are left out of the briefing's list of runs.
    BriefingRunsLeftOut,
    /// The note that older answers of the human are left out of the briefing's list of answers.
    BriefingAnswersLeftOut,
    /// The heading of the briefing's steps whose check passed.
    BriefingPlanConfirmed,
    /// The heading of the briefing's steps the agent declared done with no check that passed or failed.
    BriefingPlanDeclared,
    /// The heading of the briefing's steps the agent declared done and whose check failed.
    BriefingPlanMismatch,
    /// The heading of the briefing's steps that are not done.
    BriefingPlanNotDone,
    /// The reason of a briefing whose task was given a new session because its round went past its limit: the round, its
    /// item, the minutes `{{minutes}}` the round went on and the limit `{{limit}}` of `[limits] round_minutes` it went past.
    BriefingRoundOverdue,
    /// The question to the human after a second overdue of a round: the round, its item, the minutes `{{minutes}}` it went on,
    /// the limit `{{limit}}`, and the `{{agent}}` that already had its one new session for it.
    NoticeRoundOverdue,
    /// Tell the human that consecutive turn-limit resumes are exhausted.
    NoticeTurnLimitExhausted,
    /// Tell the human that a turn-limited run had no session to resume.
    NoticeTurnLimitNoSession,
    /// The short prompt that sends the agent to a file when its task is too long for a command line.
    PromptFile,
    /// The notification that an agent has questions.
    NoticeQuestions,
    /// The notification that a run ended with questions that cannot be read.
    NoticeQuestionsMissing,
    /// The two parts every notification about a task has: its title line is the line that gives the task's ID, its body
    /// the block that ends the notification with the first sentences of the task's brief.
    NoticeTask,
    /// The notification that a task was marked failed after the watchdog's last strike.
    NoticeHung,
    /// The notification that a task is paused for a provider's limit.
    NoticePaused,
    /// The notification that an agent reported `STATUS: FAILED`.
    NoticeFailed,
    /// The notification that an agent reported `STATUS: FAILED` twice without calling a tool, after its one retry.
    NoticeFailedNoTool,
    /// The notification that an agent's run had no tool because its hosted bus did not start.
    NoticeBusNotStarted,
    /// The notification that a run ended without a status line, with an exit code.
    NoticeNoStatus,
    /// The notification that a run a signal ended had no status line.
    NoticeNoStatusSignal,
    /// The notification that a run could not be started.
    NoticeStartFailed,
    /// The notification that a run that started could not be carried out to its end.
    NoticeRunFailed,
    /// A sandboxed run changed protected CLI settings, which were repaired.
    NoticeCliSettingsChanged,
    /// The notification that a saved questions file ends with the word of its marker without the stars, so its answers
    /// are not read.
    NoticeUnstarred,
    /// The notification that a task was handed to another agent after its original agent's provider refused it.
    NoticeAgentChanged,
    /// The notification that no agent is free to take over a task after its agent's provider refused it.
    NoticeNoFreeAgent,
    /// The notification that every task of an account is paused because its provider refused a run of one of its agents.
    NoticeAccountPaused,
    /// The notification that an account is held: a limit window of it is used up to its `hold_at`, so none of its agents
    /// starts a new run until the window resets.
    NoticeAccountHeld,
    /// The notification that free disk space is below `low_free_gb`.
    NoticeLowDisk,
    /// The notification that per-run cgroup resource limits could not be applied at daemon start.
    NoticeRunLimitsNotApplied,
    /// The notification that a run hit its configured memory or process cgroup limit.
    NoticeRunLimitHit,
    /// The removal of a team, its backup and released bytes.
    NoticeTeamRemoved,
    /// A run of a task outside an open round was refused or stopped.
    NoticeRunOutsideRound,
    /// A run stopped with no round of its own: its item was delivered, taken by the lead, or never given.
    NoticeRunOutsideRoundNone,
    /// A team on a list without items closed with commits on its lead's branch, which nothing publishes.
    NoticeItemlessWorkUnpublished,
    /// An idle team could not safely be removed.
    NoticeIdleRefused,
    /// The notification that a solo task proposed to split an item, which a solo task cannot do.
    NoticeSoloSplit,
    /// The notification that open rounds wait for disk space.
    NoticeDiskWait,
    /// The notification that a supervisor's proposal stayed unresolved at its deadline: its votes and the command to decide.
    NoticeProposalUnresolved,
    /// The line under the low-space notice that says what the reclaim of the crossing freed.
    NoticeLowDiskReclaimed,
    /// The line under the low-space notice when the reclaim of the crossing freed nothing.
    NoticeLowDiskReclaimedNone,
    /// The notification of a message an agent sent to the human on the bus: its sender, its team and its text.
    NoticeMessageToHuman,
    /// How a solo agent, a member or a coordinator keeps the plan of its task in `.agent/plan.md`, and its form.
    Plan,
    /// What a run sent back because it ended done without a plan is told.
    PlanMissing,
    /// What a run sent back because its plan does not parse is told.
    PlanUnreadable,
    /// What a run sent back because its questions file cannot be read or parsed is told.
    QuestionsUnreadable,
    /// What a member or coordinator is told on the bus at a checkpoint that finds its plan unreadable.
    PlanUnreadableNow,
    /// What a run sent back because steps of its plan are still to do or in hand is told.
    PlanUnfinished,
    /// What a run sent back because its plan lost a step of the version before is told.
    PlanLostStep,
    /// The titles appended to a lost-step correction, one `- <step> <title>` line each, so the agent can put each step
    /// back word for word.
    PlanLostStepTitles,
    /// What a run that dropped or renamed a worker step seeded from its task file is told.
    PlanWorkerStepDropped,
    /// The seeded title appended to a dropped-worker-step correction so the agent can copy it word for word.
    PlanWorkerStepTitle,
    /// What a run sent back because steps of its plan name no requirement of its item, or one it does not have, is
    /// told.
    PlanNoRequirement,
    /// What a run that starts another item than its task's previous run worked on is told: its plan starts anew.
    PlanNewItem,
    /// What a run given a task-authored worker plan is told: keep stage 1 and extend it.
    PlanSeeded,
    /// What a run sent back because a step check failed is told.
    PlanMismatch,
    /// What a run whose step check was refused because it ran the gate is told on its next run.
    PlanGateRefused,
    /// What the end of a failed sandboxed gate's log tells the agent when a step log shows refused file access: the
    /// gate's sandbox is the daemon's, what it lets a test write, and what to do about it.
    GateSandboxRefusals,
    /// The questions file the harness writes for the human when a task was sent back for its plan as often as
    /// `[plan] bounces` allows.
    NoticePlanQuestion,
    /// The question to the human what becomes of a task after the last step of the ladder went bad too.
    NoticeLastStep,
    /// The question to the human what becomes of a member's task after the last step when the team's lead cannot use its
    /// work.
    NoticeLastStepNoLead,
    /// What the hook of `git commit` tells an agent whose commit it refused: the findings, and how to make the commit
    /// the rule allows. Its only variable holds the lines of [`HarnessPrompt::CommitRefusedLines`],
    /// [`HarnessPrompt::CommitRefusedWhole`] and [`HarnessPrompt::CommitRefusedMixed`].
    CommitRefused,
    /// The finding of a refused commit that takes some lines out of a frozen test.
    CommitRefusedLines,
    /// The finding of a refused commit that takes a whole frozen test out: deletes it, or replaces a binary one.
    CommitRefusedWhole,
    /// The finding of a refused `TEST-FIX:` commit that also changes files that are not tests.
    CommitRefusedMixed,
    /// What the hook of `git commit` tells an agent whose commit has no `Step:` trailer, or one that names no step of
    /// its plan.
    CommitRefusedStep,
    /// What the hook of `git commit` tells an agent of a team that publishes every item from its own branch whose
    /// merge commit would bring in a commit no part of `origin/<base>`: which commit the merge brings in, the base
    /// that may be merged instead, and what to run to undo the merge.
    ForeignMerge,
    /// What the hook of `git commit` adds to [`HarnessPrompt::ForeignMerge`] when the refusal could not be left in the
    /// log of the run: the refusal stands, and the text says why the note is missing.
    ForeignMergeUnnoted,
}

impl HarnessPrompt {
    /// Every text of the catalog.
    pub const ALL: &'static [Self] = &[
        Self::Context,
        Self::Serena,
        Self::SerenaRemind,
        Self::Sandbox,
        Self::StrictPrograms,
        Self::RoleSolo,
        Self::Findings,
        Self::RoleCoordinatorPerItem,
        Self::RoleCoordinator,
        Self::RoleMemberPerItem,
        Self::RoleMember,
        Self::RoleWorker,
        Self::RoleReviewer,
        Self::InvestigationRequest,
        Self::InvestigationSplit,
        Self::InvestigationConflict,
        Self::Brief,
        Self::Item,
        Self::ItemExpected,
        Self::ItemChecks,
        Self::TeamItemsPerItem,
        Self::TeamItems,
        Self::TeamItem,
        Self::Checkpoint,
        Self::CheckpointState,
        Self::ResumeHang,
        Self::ResumeRestart,
        Self::ResumeLimit,
        Self::ResumeTurnLimit,
        Self::ResumeNoStatus,
        Self::ResumeReported,
        Self::NoToolCall,
        Self::Briefing,
        Self::LeadBriefingPerItem,
        Self::LeadBriefing,
        Self::LeadBriefingLastMessage,
        Self::LeadBriefingCheckpoint,
        Self::BriefingWorker,
        Self::BriefingReview,
        Self::BriefingInvestigation,
        Self::ReviewFindingsFile,
        Self::BriefingContext,
        Self::BriefingContextUnknown,
        Self::BriefingLastMessage,
        Self::BriefingLastMessageHistory,
        Self::BriefingMessageCut,
        Self::BriefingMessagesLeftOut,
        Self::BriefingAccountChanged,
        Self::BriefingInvestigationAccountChanged,
        Self::BriefingInvestigationPlan,
        Self::BriefingRunsLeftOut,
        Self::BriefingAnswersLeftOut,
        Self::BriefingPlanConfirmed,
        Self::BriefingPlanDeclared,
        Self::BriefingPlanMismatch,
        Self::BriefingPlanNotDone,
        Self::BriefingRoundOverdue,
        Self::NoticeRoundOverdue,
        Self::NoticeTurnLimitExhausted,
        Self::NoticeTurnLimitNoSession,
        Self::PromptFile,
        Self::NoticeQuestions,
        Self::NoticeQuestionsMissing,
        Self::NoticeTask,
        Self::NoticeHung,
        Self::NoticePaused,
        Self::NoticeFailed,
        Self::NoticeFailedNoTool,
        Self::NoticeBusNotStarted,
        Self::NoticeNoStatus,
        Self::NoticeNoStatusSignal,
        Self::NoticeStartFailed,
        Self::NoticeRunFailed,
        Self::NoticeCliSettingsChanged,
        Self::NoticeUnstarred,
        Self::NoticeAgentChanged,
        Self::NoticeNoFreeAgent,
        Self::NoticeAccountPaused,
        Self::NoticeAccountHeld,
        Self::NoticeLowDisk,
        Self::NoticeRunLimitsNotApplied,
        Self::NoticeRunLimitHit,
        Self::NoticeTeamRemoved,
        Self::NoticeRunOutsideRound,
        Self::NoticeRunOutsideRoundNone,
        Self::NoticeItemlessWorkUnpublished,
        Self::NoticeIdleRefused,
        Self::NoticeSoloSplit,
        Self::NoticeDiskWait,
        Self::NoticeProposalUnresolved,
        Self::NoticeLowDiskReclaimed,
        Self::NoticeLowDiskReclaimedNone,
        Self::NoticeMessageToHuman,
        Self::Plan,
        Self::PlanMissing,
        Self::PlanUnreadable,
        Self::QuestionsUnreadable,
        Self::PlanUnreadableNow,
        Self::PlanUnfinished,
        Self::PlanLostStep,
        Self::PlanLostStepTitles,
        Self::PlanWorkerStepDropped,
        Self::PlanWorkerStepTitle,
        Self::PlanNoRequirement,
        Self::PlanNewItem,
        Self::PlanSeeded,
        Self::PlanMismatch,
        Self::PlanGateRefused,
        Self::GateSandboxRefusals,
        Self::NoticePlanQuestion,
        Self::NoticeLastStep,
        Self::NoticeLastStepNoLead,
        Self::CommitRefused,
        Self::CommitRefusedLines,
        Self::CommitRefusedWhole,
        Self::CommitRefusedMixed,
        Self::CommitRefusedStep,
        Self::ForeignMerge,
        Self::ForeignMergeUnnoted,
    ];

    /// Where the text is, who reads it and which variables it uses.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive arm per catalog text keeps the paths and variables auditable together"
    )]
    pub const fn spec(self) -> PromptSpec {
        match self {
            Self::Context => PromptSpec::new(
                "harness/run/context.md",
                Audience::Model,
                &["agent", "task", "repo", "worktree", "questions_file", "number"],
            ),
            Self::Serena => PromptSpec::new("harness/run/serena.md", Audience::Model, &[]),
            Self::SerenaRemind => PromptSpec::new("harness/run/serena-remind.md", Audience::Model, &["count"]),
            Self::StrictPrograms => PromptSpec::new("harness/run/strict-programs.md", Audience::Model, &["programs"]),
            Self::Sandbox => PromptSpec::new("harness/run/sandbox.md", Audience::Model, &[]),
            Self::Findings => PromptSpec::new("harness/run/findings.md", Audience::Model, &["findings"]),
            Self::RoleSolo => PromptSpec::new("harness/run/role-solo.md", Audience::Model, &[]),
            Self::RoleCoordinatorPerItem => {
                PromptSpec::new("harness/run/role-coordinator-per-item.md", Audience::Model, &[])
            }
            Self::RoleCoordinator => PromptSpec::new("harness/run/role-coordinator.md", Audience::Model, &[]),
            Self::RoleMemberPerItem => PromptSpec::new("harness/run/role-member-per-item.md", Audience::Model, &[]),
            Self::RoleMember => PromptSpec::new("harness/run/role-member.md", Audience::Model, &[]),
            Self::RoleWorker => PromptSpec::new("harness/run/role-worker.md", Audience::Model, &[]),
            Self::RoleReviewer => PromptSpec::new("harness/run/role-reviewer.md", Audience::Model, &[]),
            Self::InvestigationRequest => PromptSpec::new(
                "harness/run/role-investigation.md",
                Audience::Model,
                &["investigation_id", "from_agent", "branch", "question", "context"],
            ),
            Self::InvestigationSplit => PromptSpec::new(
                "harness/run/role-investigation-split.md",
                Audience::Model,
                &["item", "item_text", "part_limit", "question"],
            ),
            Self::InvestigationConflict => PromptSpec::new(
                "harness/run/role-investigation-conflict.md",
                Audience::Model,
                &["item", "pr_number", "branch", "base", "question"],
            ),
            Self::Brief => PromptSpec::new("harness/run/brief.md", Audience::Model, &["brief"]),
            Self::Item => PromptSpec::new(
                "harness/run/item.md",
                Audience::Model,
                &["item_id", "item_title", "item_description"],
            ),
            Self::ItemExpected => PromptSpec::new("harness/run/item-expected.md", Audience::Model, &["expected"]),
            Self::ItemChecks => PromptSpec::new("harness/run/item-checks.md", Audience::Model, &["checks"]),
            Self::TeamItemsPerItem => PromptSpec::new("harness/run/team-items-per-item.md", Audience::Model, &[]),
            Self::TeamItems => PromptSpec::new("harness/run/team-items.md", Audience::Model, &[]),
            Self::TeamItem => PromptSpec::new(
                "harness/run/team-item.md",
                Audience::Model,
                &["item_id", "item_title", "item_description", "who"],
            ),
            Self::Checkpoint => PromptSpec::new("harness/run/checkpoint.md", Audience::Model, &["checkpoint"]),
            Self::CheckpointState => PromptSpec::new(
                "harness/run/checkpoint-state.md",
                Audience::Model,
                &["meant", "done", "left", "cause", "time", "head"],
            ),
            Self::ResumeHang => PromptSpec::new("harness/run/resume-hang.md", Audience::Model, &["minutes"]),
            Self::ResumeRestart => PromptSpec::new("harness/run/resume-restart.md", Audience::Model, &[]),
            Self::ResumeTurnLimit => PromptSpec::new("harness/run/resume-turn-limit.md", Audience::Model, &[]),
            Self::ResumeNoStatus => PromptSpec::new("harness/run/resume-no-status.md", Audience::Model, &[]),
            Self::ResumeReported => {
                PromptSpec::new("harness/run/resume-reported.md", Audience::Model, &["session_prompt"])
            }
            Self::NoToolCall => PromptSpec::new("harness/run/no-tool-call.md", Audience::Model, &["agent"]),
            Self::Briefing => PromptSpec::new(
                "harness/run/briefing.md",
                Audience::Model,
                &[
                    "reason",
                    "task",
                    "prompt",
                    "base",
                    "branch",
                    "commits",
                    "uncommitted",
                    "snapshot",
                    "plan",
                    "runs",
                    "runs_left_out",
                    "answers",
                    "answers_left_out",
                    "left_out",
                    "messages",
                    "pull_request",
                    "review_state",
                    "findings",
                    "checkpoint",
                    "reason_note",
                ],
            ),
            Self::LeadBriefingPerItem => lead_briefing_spec("harness/run/lead-briefing-per-item.md"),
            Self::LeadBriefing => lead_briefing_spec("harness/run/lead-briefing.md"),
            Self::LeadBriefingLastMessage => PromptSpec::new(
                "harness/run/lead-briefing-last-message.md",
                Audience::Model,
                &["message"],
            ),
            Self::LeadBriefingCheckpoint => PromptSpec::new(
                "harness/run/lead-briefing-checkpoint.md",
                Audience::Model,
                &["checkpoint"],
            ),
            Self::BriefingWorker => PromptSpec::new("harness/run/briefing-worker.md", Audience::Model, &["checkpoint"]),
            Self::BriefingReview => PromptSpec::new(
                "harness/run/briefing-review.md",
                Audience::Model,
                &["pull_request", "pass", "checkpoint"],
            ),
            Self::BriefingInvestigation => PromptSpec::new(
                "harness/run/briefing-investigation.md",
                Audience::Model,
                &["checkpoint"],
            ),
            Self::ReviewFindingsFile => {
                PromptSpec::new("harness/run/review-findings-file.md", Audience::Model, &["file"])
            }
            Self::BriefingMessagesLeftOut => {
                PromptSpec::new("harness/run/briefing-messages-left-out.md", Audience::Model, &[])
            }
            Self::BriefingContext => PromptSpec::new("harness/run/briefing-context.md", Audience::Model, &["context"]),
            Self::BriefingContextUnknown => {
                PromptSpec::new("harness/run/briefing-context-unknown.md", Audience::Model, &[])
            }
            Self::BriefingLastMessage => {
                PromptSpec::new("harness/run/briefing-last-message.md", Audience::Model, &["message"])
            }
            Self::BriefingLastMessageHistory => PromptSpec::new(
                "harness/run/briefing-last-message-history.md",
                Audience::Model,
                &["message"],
            ),
            Self::BriefingMessageCut => {
                PromptSpec::new("harness/run/briefing-message-cut.md", Audience::Model, &["limit"])
            }
            Self::BriefingAccountChanged => {
                PromptSpec::new("harness/run/briefing-account-changed.md", Audience::Model, &[])
            }
            Self::BriefingInvestigationAccountChanged => PromptSpec::new(
                "harness/run/briefing-investigation-account-changed.md",
                Audience::Model,
                &[],
            ),
            Self::BriefingInvestigationPlan => {
                PromptSpec::new("harness/run/briefing-investigation-plan.md", Audience::Model, &["plan"])
            }
            Self::BriefingRunsLeftOut => PromptSpec::new("harness/run/briefing-runs-left-out.md", Audience::Model, &[]),
            Self::BriefingAnswersLeftOut => {
                PromptSpec::new("harness/run/briefing-answers-left-out.md", Audience::Model, &[])
            }
            Self::BriefingPlanConfirmed => {
                PromptSpec::new("harness/run/briefing-plan-confirmed.md", Audience::Model, &[])
            }
            Self::BriefingPlanDeclared => {
                PromptSpec::new("harness/run/briefing-plan-declared.md", Audience::Model, &[])
            }
            Self::BriefingPlanMismatch => {
                PromptSpec::new("harness/run/briefing-plan-mismatch.md", Audience::Model, &[])
            }
            Self::BriefingPlanNotDone => PromptSpec::new("harness/run/briefing-plan-not-done.md", Audience::Model, &[]),
            Self::BriefingRoundOverdue => PromptSpec::new(
                "harness/run/briefing-round-overdue.md",
                Audience::Model,
                &["round", "item", "minutes", "limit"],
            ),
            Self::NoticeRoundOverdue => PromptSpec::new(
                "harness/run/notice-round-overdue.md",
                Audience::Human,
                &["round", "item", "minutes", "limit", "agent"],
            ),
            Self::NoticeTurnLimitExhausted => PromptSpec::new(
                "harness/run/notice-turn-limit-exhausted.md",
                Audience::Human,
                &["agent", "task", "count", "limit"],
            ),
            Self::NoticeTurnLimitNoSession => PromptSpec::new(
                "harness/run/notice-turn-limit-no-session.md",
                Audience::Human,
                &["agent", "task"],
            ),
            Self::ResumeLimit => PromptSpec::new("harness/run/resume-limit.md", Audience::Model, &[]),
            Self::PromptFile => PromptSpec::new("harness/run/prompt-file.md", Audience::Model, &["path"]),
            Self::NoticeQuestions => PromptSpec::new(
                "harness/run/notice-questions.md",
                Audience::Human,
                &["agent", "task", "number", "file"],
            ),
            Self::NoticeQuestionsMissing => PromptSpec::new(
                "harness/run/notice-questions-missing.md",
                Audience::Human,
                &["agent", "task", "file", "reason"],
            ),
            Self::NoticeTask => PromptSpec::new("harness/run/notice-task.md", Audience::Human, &["task", "excerpt"]),
            Self::NoticeHung => PromptSpec::new(
                "harness/run/notice-hung.md",
                Audience::Human,
                &["agent", "task", "minutes", "strikes"],
            ),
            Self::NoticePaused => PromptSpec::new(
                "harness/run/notice-paused.md",
                Audience::Human,
                &["agent", "task", "until", "reason", "kind", "evidence"],
            ),
            Self::NoticeFailed => PromptSpec::new(
                "harness/run/notice-failed.md",
                Audience::Human,
                &["agent", "task", "message"],
            ),
            Self::NoticeFailedNoTool => PromptSpec::new(
                "harness/run/notice-failed-no-tool.md",
                Audience::Human,
                &["agent", "task", "cli", "model", "message"],
            ),
            Self::NoticeBusNotStarted => PromptSpec::new(
                "harness/run/notice-bus-not-started.md",
                Audience::Human,
                &["agent", "task", "cli", "model", "message"],
            ),
            Self::NoticeNoStatus => PromptSpec::new(
                "harness/run/notice-no-status.md",
                Audience::Human,
                &["agent", "task", "exit"],
            ),
            Self::NoticeNoStatusSignal => PromptSpec::new(
                "harness/run/notice-no-status-signal.md",
                Audience::Human,
                &["agent", "task"],
            ),
            Self::NoticeStartFailed => PromptSpec::new(
                "harness/run/notice-start-failed.md",
                Audience::Human,
                &["agent", "task", "reason"],
            ),
            Self::NoticeRunFailed => PromptSpec::new(
                "harness/run/notice-run-failed.md",
                Audience::Human,
                &["agent", "task", "reason"],
            ),
            Self::NoticeCliSettingsChanged => PromptSpec::new(
                "harness/run/notice-cli-settings-changed.md",
                Audience::Human,
                &["agent", "task", "files"],
            ),
            Self::NoticeUnstarred => PromptSpec::new(
                "harness/run/notice-unstarred.md",
                Audience::Human,
                &["agent", "task", "file"],
            ),
            Self::NoticeAgentChanged => PromptSpec::new(
                "harness/run/notice-agent-changed.md",
                Audience::Human,
                &[
                    "agent",
                    "task",
                    "refused_agent",
                    "refused_provider",
                    "return_at",
                    "new_agent",
                ],
            ),
            Self::NoticeNoFreeAgent => PromptSpec::new(
                "harness/run/notice-no-free-agent.md",
                Audience::Human,
                &["agent", "task", "refused_agent", "refused_provider", "return_at"],
            ),
            Self::NoticeAccountPaused => PromptSpec::new(
                "harness/run/notice-account-paused.md",
                Audience::Human,
                &["agent", "task", "account", "agents", "until", "reason", "tasks"],
            ),
            Self::NoticeAccountHeld => PromptSpec::new(
                "harness/run/notice-account-held.md",
                Audience::Human,
                &["account", "agents", "until", "window", "used", "hold_at"],
            ),
            Self::NoticeIdleRefused => PromptSpec::new(
                "harness/run/notice-idle-refused.md",
                Audience::Human,
                &["team", "reason"],
            ),
            Self::NoticeSoloSplit => {
                PromptSpec::new("harness/run/notice-solo-split.md", Audience::Human, &["task", "item"])
            }
            Self::NoticeTeamRemoved => PromptSpec::new(
                "harness/run/notice-removed.md",
                Audience::Human,
                &["team", "reason", "bundle", "bytes"],
            ),
            Self::NoticeRunOutsideRound => PromptSpec::new(
                "harness/run/notice-outside-round.md",
                Audience::Human,
                &["task", "team", "agent", "rounds"],
            ),
            Self::NoticeRunOutsideRoundNone => PromptSpec::new(
                "harness/run/notice-outside-round-none.md",
                Audience::Human,
                &["agent", "team"],
            ),
            Self::NoticeItemlessWorkUnpublished => PromptSpec::new(
                "harness/run/notice-itemless-work.md",
                Audience::Human,
                &["team", "task", "branch", "commits"],
            ),
            Self::NoticeLowDisk => PromptSpec::new(
                "harness/run/notice-low-disk.md",
                Audience::Human,
                &["free", "limit", "worktrees"],
            ),
            Self::NoticeRunLimitsNotApplied => PromptSpec::new(
                "harness/run/notice-run-limits-not-applied.md",
                Audience::Human,
                &["reason", "limits"],
            ),
            Self::NoticeRunLimitHit => PromptSpec::new(
                "harness/run/notice-run-limit-hit.md",
                Audience::Human,
                &["agent", "task", "reason"],
            ),
            Self::NoticeDiskWait => {
                PromptSpec::new("harness/run/notice-disk-wait.md", Audience::Human, &["free", "min"])
            }
            Self::NoticeProposalUnresolved => PromptSpec::new(
                "harness/run/notice-proposal-unresolved.md",
                Audience::Human,
                &["proposal", "by", "command", "reason", "votes"],
            ),
            Self::NoticeLowDiskReclaimed => PromptSpec::new(
                "harness/run/notice-low-disk-reclaimed.md",
                Audience::Human,
                &["freed", "build_dirs", "teams"],
            ),
            Self::NoticeLowDiskReclaimedNone => {
                PromptSpec::new("harness/run/notice-low-disk-reclaimed-none.md", Audience::Human, &[])
            }
            Self::NoticeMessageToHuman => PromptSpec::new(
                "harness/run/notice-message-to-human.md",
                Audience::Human,
                &["from", "team", "text"],
            ),
            Self::Plan => PromptSpec::new("harness/run/plan.md", Audience::Model, &[]),
            Self::PlanMissing => PromptSpec::new("harness/run/plan-missing.md", Audience::Model, &[]),
            Self::PlanUnreadable => PromptSpec::new("harness/run/plan-unreadable.md", Audience::Model, &["error"]),
            Self::QuestionsUnreadable => PromptSpec::new(
                "harness/run/questions-unreadable.md",
                Audience::Model,
                &["error", "file"],
            ),
            Self::PlanUnreadableNow => {
                PromptSpec::new("harness/run/plan-unreadable-now.md", Audience::Model, &["error"])
            }
            Self::PlanUnfinished => PromptSpec::new("harness/run/plan-unfinished.md", Audience::Model, &["steps"]),
            Self::PlanLostStep => PromptSpec::new("harness/run/plan-lost-step.md", Audience::Model, &["steps"]),
            Self::PlanLostStepTitles => {
                PromptSpec::new("harness/run/plan-lost-step-titles.md", Audience::Model, &["titles"])
            }
            Self::PlanWorkerStepDropped => {
                PromptSpec::new("harness/run/plan-worker-step-dropped.md", Audience::Model, &["step"])
            }
            Self::PlanWorkerStepTitle => PromptSpec::new(
                "harness/run/plan-worker-step-title.md",
                Audience::Model,
                &["step", "title"],
            ),
            Self::PlanNoRequirement => PromptSpec::new(
                "harness/run/plan-no-requirement.md",
                Audience::Model,
                &["known", "unknown", "without"],
            ),
            Self::PlanNewItem => PromptSpec::new("harness/run/plan-new-item.md", Audience::Model, &["item_id"]),
            Self::PlanSeeded => PromptSpec::new("harness/run/plan-seeded.md", Audience::Model, &["item_id"]),
            Self::PlanMismatch => PromptSpec::new(
                "harness/run/plan-mismatch.md",
                Audience::Model,
                &["check", "output", "reason", "step", "title"],
            ),
            Self::PlanGateRefused => PromptSpec::new(
                "harness/run/plan-gate-refused.md",
                Audience::Model,
                &["command", "step"],
            ),
            Self::GateSandboxRefusals => {
                PromptSpec::new("harness/run/gate-sandbox-refusals.md", Audience::Model, &["steps"])
            }
            Self::NoticePlanQuestion => PromptSpec::new(
                "harness/run/notice-plan-question.md",
                Audience::Human,
                &["task", "agent", "count", "reason"],
            ),
            Self::NoticeLastStep => last_step_spec(),
            Self::NoticeLastStepNoLead => last_step_no_lead_spec(),
            Self::CommitRefused => PromptSpec::new("harness/run/commit-refused.md", Audience::Model, &["findings"]),
            Self::CommitRefusedLines => PromptSpec::new(
                "harness/run/commit-refused-lines.md",
                Audience::Model,
                &["path", "red", "count"],
            ),
            Self::CommitRefusedWhole => {
                PromptSpec::new("harness/run/commit-refused-whole.md", Audience::Model, &["path", "red"])
            }
            Self::CommitRefusedMixed => {
                PromptSpec::new("harness/run/commit-refused-mixed.md", Audience::Model, &["files"])
            }
            Self::CommitRefusedStep => PromptSpec::new(
                "harness/run/commit-refused-step.md",
                Audience::Model,
                &["named", "steps"],
            ),
            Self::ForeignMerge => PromptSpec::new("harness/run/foreign-merge.md", Audience::Model, &["merged", "base"]),
            Self::ForeignMergeUnnoted => {
                PromptSpec::new("harness/run/foreign-merge-unnoted.md", Audience::Model, &["error"])
            }
        }
    }
}

/// The briefing of a member's work as its lead is told: the facts of [`HarnessPrompt::Briefing`] without the prompt.
const fn lead_briefing_spec(path: &'static str) -> PromptSpec {
    PromptSpec::new(
        path,
        Audience::Model,
        &[
            "reason",
            "task",
            "base",
            "branch",
            "commits",
            "uncommitted",
            "snapshot",
            "plan",
            "runs",
            "runs_left_out",
            "answers",
            "answers_left_out",
            "left_out",
            "messages",
        ],
    )
}

/// The question to the human after the last step of the ladder: the task, the agent that holds it, those that held it
/// before, and why its runs went bad.
const fn last_step_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/run/notice-last-step.md",
        Audience::Human,
        &["task", "agent", "held", "reason"],
    )
}

/// The question to the human after the last step of the ladder when the team's lead cannot use a member's work: the task,
/// the agent that holds it, those that held it before, and why its runs went bad.
const fn last_step_no_lead_spec() -> PromptSpec {
    PromptSpec::new(
        "harness/run/notice-last-step-no-lead.md",
        Audience::Human,
        &["task", "agent", "held", "reason"],
    )
}
