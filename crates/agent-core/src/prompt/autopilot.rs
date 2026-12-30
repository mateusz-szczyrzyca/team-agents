//! The texts of the autopilot: what is written on a pull request, what a reviewer and the team are told, and what the
//! human is told about a pull request (`prompts/harness/pr/<name>.md` and `prompts/harness/review/<name>.md`).
//!
//! They are a fourth catalog beside [`PromptId`](super::PromptId), [`HarnessPrompt`](super::HarnessPrompt) and
//! [`TeamPrompt`](super::TeamPrompt), with the same shape — a file under [`PROMPTS_DIR`](super::PROMPTS_DIR), an
//! [`Audience`] and the variables its text uses — and two directories of their own, which the integration test
//! `tests/harness_autopilot_prompts.rs` checks against the entries. What goes on GitHub is English only, so it is for
//! [`Audience::Model`]; only the notifications (`notice-*.md`) are for the human.

use super::{Audience, PromptSpec};

/// Every text of the autopilot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AutopilotPrompt {
    /// Return a delivery claim whose evidence could not be verified.
    DeliveryRefused,
    /// Describe a delivered item waiting for its owning PR.
    WaitMerge,
    /// Describe an idle round in status output.
    WaitNothing,
    /// Wake a round whose next scheduling obligation is missing.
    WaitNothingWake,
    /// Describe an idle round in status output.
    WaitCorrection,
    /// Describe an idle round in status output.
    WaitHuman,
    /// Describe an idle round in status output.
    WaitOpinion,
    /// Describe an idle round in status output.
    WaitReview,
    /// Describe a review waiting for an available independent investigator.
    WaitInvestigator,
    /// Describe an approved item waiting for a free security checker.
    WaitSecurityChecker,
    /// Describe an approved item whose security check runs in a checker's task.
    WaitSecurity,
    /// Describe an idle round in status output.
    WaitGate,
    /// Describe an idle round waiting for its holder's pool worker.
    WaitWorker,
    /// Describe an idle round whose queued run has not started yet.
    WaitQueued,
    /// Add to a wait of a queued run that goes after the run of its agent in another team: the agent and the team.
    WaitBehind,
    /// The wait of a round whose task is paused by its provider: the agent whose provider refused it and the time it returns.
    WaitProvider,
    /// The wait of a round whose task the human stopped: the task and the time it was stopped.
    WaitResume,
    /// The wait of a round whose task the human stopped, when the time it was stopped is not known: the task.
    WaitResumeUndated,
    /// The wait of a round whose task the human paused: the task and the time it was paused.
    WaitUnpause,
    /// The wait of a round whose task the human paused, when the time it was paused is not known: the task.
    WaitUnpauseUndated,
    /// The wait of a round with its owner and the time since which it is owed.
    WaitOwned,
    /// The wait of a round with its owner, when the time since which it is owed is not known.
    WaitOwnedUndated,
    /// The name of the lead as the owner of a wait.
    WaitOwnerLead,
    /// The name of the human as the owner of a wait.
    WaitOwnerHuman,
    /// The name of the reviewers as the owner of a wait.
    WaitOwnerReviewers,
    /// The name of the harness as the owner of a wait.
    WaitOwnerHarness,
    /// Ask an independent investigator to check one finding at the handed-over commit.
    ReviewOpinionRequest,
    /// Return an unchanged fix pass that requires a commit.
    ReviewFixNoCommit,
    /// Explain why the unchanged fix pass cannot enter verification.
    ReviewFixNoCommitReason,
    /// The missing outcome named in an exhausted handover notice.
    ReviewFixNoCommitUndone,
    /// Ask the human to recover a handover after its corrections are exhausted.
    NoticeHandoverHeld,
    /// Return an opinion report that lacks a verdict or supporting evidence.
    ReviewOpinionCorrection,
    /// Offer the permitted second-opinion answer in a fix-pass prompt.
    ReviewOpinionOffer,
    /// Show the investigator, outcome and evidence beside a finding.
    ReviewOpinionResult,
    /// Return confirmed blockers to the lead for fixes in the current pass.
    ReviewOpinionConfirmed,
    /// Describe the allowed answers for an unused blocker with permission enabled.
    ReviewResponseOpinion,
    /// The title of a pull request.
    PrTitle,
    /// The description of a pull request.
    PrBody,
    /// One item in the description of a pull request.
    PrBodyItem,
    /// The expected result of an item, in the description of a pull request.
    PrBodyExpected,
    /// The checks of an item, in the description of a pull request.
    PrBodyChecks,
    /// The comment that tells the reviewers a fix pass updated the pull request.
    PrUpdate,
    /// The finding of one failed stage check, given to the fixer.
    StageFinding,
    /// The question to the human at the fix-pass limit of a failed stage check.
    StageQuestion,
    /// Measured pull request size.
    PrSize,
    /// Task-authored path allowances used by this round.
    PrAllowedBeforehand,
    /// What the human allowed in the checks for the items of this round.
    PrAllowedByTheHuman,
    /// Durable evidence that this team started with unpublished base commits.
    PrUnpushedBase,
    /// The steps of the round's plans that workers did, as the harness lists them.
    PrWorkerSteps,
    /// The steps of the round's plans whose requests for a worker came back to the requester, as the harness lists them.
    PrReturnedSteps,
    /// Durable split identity, approval authority and executor.
    PrSplit,
    /// The lead's instructions after GitHub refused an approved pull request for a conflict with its base.
    PrMergeConflict,
    /// Like [`Self::PrMergeConflict`], for a repository whose versions and `WhatsNew` file the harness writes: it leaves
    /// those files to the harness.
    MergeConflictRelease,
    /// The lead's instructions to put a merge conflict to the human, when its passes are used up.
    PrMergeConflictAsk,
    /// Message to the holder when reverting a pending release commit conflicts and the human must be asked.
    PrReleaseRevertConflict,
    /// Gate provenance for a pull request.
    PrGate,
    /// A passing retry after a failed gate.
    PrGateRetry,
    /// The publishing holder's instructions after the merged base fails its gate.
    BaseGateFailed,
    /// Missing lead contribution.
    PrNoLead,
    /// Instructions for the lead contribution file.
    PrLeadInstructions,
    /// Matching-head gate handed to a reviewer.
    ReviewGate,
    /// Missing matching-head gate.
    ReviewGateMissing,
    /// What the lead is told when publication cannot succeed.
    PublishFailed,
    /// What the lead is told when publication cannot succeed because it rewrote a pushed commit whose tree changed.
    RewrittenBranch,
    /// The question written for the human when publication cannot succeed.
    NoticePublishQuestion,
    /// What the lead is told when it is done and the gate has not passed at the tip of its branch.
    GateNotPassed,
    /// What the lead is told when the gate ran fewer tests than the branch lists.
    GateTestCensusMismatch,
    /// What the lead is told when it is done, the gate passed, and its branch contains none of the finished items.
    BranchNotJoined,
    /// What the holder of a `PerItem` branch is told when its branch carries commits from another item or a non-base merge.
    ForeignCommits,
    /// What the lead is told when every task of its team sleeps and an item is unfinished.
    TeamAsleep,
    /// The notification that a team sleeps with work unfinished after its lead was woken for it.
    NoticeTeamAsleep,
    /// The notification that a member sleeps with its item unfinished after it and its lead were told so.
    NoticeMemberStuck,
    /// The notification that a team waits for a standing item behind a failed member while its lead is done.
    NoticeStandingItem,
    /// What the lead is told when it is done, its gate passed, and a failed member has work its branch lacks.
    MemberWorkLacks,
    /// The notification that a failed member has work the lead's branch lacks, and the lead ended without it.
    NoticeMemberWorkLeft,
    /// The notification that a pull request is approved and waits for the human to merge it.
    NoticeApproved,
    /// The notification that a pull request could not be opened or updated.
    NoticePublishFailed,
    /// The lead repeatedly supplied an invalid fix response.
    NoticeResponseRefused,
    /// A verdict was present but the reviewer report was refused.
    NoticeReportRefused,
    /// A security checker blocked an approved pull request, or its report needs the human.
    NoticeSecurity,
    /// The notification that an approved pull request could not be merged.
    NoticeMergeFailed,
    /// The notification that a step of the harness waits for GitHub, which refuses it.
    NoticeGithubRefused,
    /// Recovery wakes of an idle round are exhausted.
    NoticeWaitNothing,
    /// The notification that a pull request was closed without being merged.
    NoticeClosed,
    /// What a reviewer is told about the pull request it reviews.
    ReviewRequest,
    /// The reviewed split part and the scope delivered by its siblings.
    ReviewPart,
    /// The explicit value of an empty sibling group in a split review.
    ReviewPartNone,
    /// Independence instructions for first-pass reviewers without a bus.
    ReviewIndependent,
    /// A later pass checks findings and the changes since the preceding review.
    ReviewVerification,
    /// The diff command for an ancestor reviewed commit.
    ReviewVerificationChanges,
    /// The fallback diff when the lead rewrote the reviewed history.
    ReviewVerificationRewritten,
    /// The review the harness posts on the pull request for a reviewer's report.
    ReviewComment,
    /// The verdict line of an approved review.
    ReviewVerdictApprove,
    /// The verdict line of a review that requests changes.
    ReviewVerdictRequestChanges,
    /// The comment the harness posts on the pull request for a security checker's report, under a heading of its own.
    SecurityReviewComment,
    /// The verdict line of a security check that passes the change.
    SecurityVerdictPass,
    /// The verdict line of a security check that blocks the change.
    SecurityVerdictBlock,
    /// The verdict line of a security check that asks the human.
    SecurityVerdictAskHuman,
    /// What the lead of a team is told when the reviewers asked for changes.
    ReviewFixPass,
    /// Explains how a qualified member hands its fixes back to the integration lead.
    ReviewMemberFix,
    /// Explains how a member of a team that publishes each item on its own fixes its own pull request.
    ReviewMemberFixPerItem,
    /// The one-time explanation protocol.
    ReviewExplanationVote,
    /// The one-time explanation protocol.
    ReviewExplanation,
    /// The one-time explanation protocol.
    ReviewDisputes,
    /// The one-time explanation protocol.
    ReviewResponseInvalid,
    /// The verdict answer correction.
    ReviewMistakeVerdict,
    /// The malformed answer correction.
    ReviewMistakeMalformed,
    /// The after-findings answer correction.
    ReviewMistakeAfterFindings,
    /// The missing answer correction.
    ReviewMistakeMissing,
    /// The forbidden answer correction.
    ReviewMistakeForbidden,
    /// The after-status answer correction.
    ReviewMistakeAfterStatus,
    /// The duplicate answer correction.
    ReviewMistakeDuplicate,
    /// The unknown answer correction.
    ReviewMistakeUnknown,
    /// Permitted increases from minor.
    ReviewRaiseMajor,
    /// Permitted increase from major to blocker.
    ReviewRaiseBlocker,
    /// Verifier forms for a pending explanation.
    ReviewVerifierPending,
    /// Verifier forms without a pending explanation.
    ReviewVerifierResolved,
    /// One numbered permitted answer.
    ReviewResponseForm,
    /// The answers a verifier may give, beside an open finding of its brief.
    ReviewVerifierAnswer,
    /// Source evidence and all available answers after a refused line.
    ReviewAnswerDiagnostic,
    /// The same for a refused line whose label is no finding number.
    ReviewAnswerDiagnosticUnnumbered,
    /// Correction for a refused line whose label is no finding number.
    ReviewResponseUnnumbered,
    /// Correction for an unknown blocking finding number.
    ReviewResponseNumbers,
    /// Correction allowing an unused major explanation.
    ReviewResponseExplain,
    /// Correction requiring a code fix.
    ReviewResponseFixed,
    /// The lead's answer accepting a finding the human accepted as a known limitation in a questions file (#842).
    ReviewResponseAccepted,
    /// The one-time explanation protocol.
    ReviewFixResponse,
    /// Tell a lead woken during an open fix pass that the pass is still open and its response is due.
    ReviewFixPassOpen,
    /// The line that names the file holding the full text of the findings of the fix pass, for every later prompt of it.
    ReviewFixPassFile,
    /// Tell a lead whose worktree has another branch out, and cannot be switched without losing changes, to commit them
    /// and switch to the branch of its item before the fix pass.
    ReviewFixPassOtherBranch,
    /// Tell a lead that is done, with another branch out and no gate passed at the tip of its item's branch, to switch to
    /// the item's branch and run the gate there.
    ReviewOffBranch,
    /// One reviewer's report among the findings the lead is given.
    ReviewFinding,
    /// What the lead is told when the fix passes are used up: to ask the human.
    ReviewAskHuman,
    /// What a reviewer is told when its report has no verdict.
    ReviewVerdictMissing,
    /// What a security checker of an approved pull request is asked.
    SecurityRequest,
    /// The question the human is asked when the security checker cannot say the change is safe.
    SecurityQuestion,
    /// What a security checker that gave no readable verdict is told.
    SecurityVerdictMissing,
    /// What a solo task that a message woke is told first: to read its messages.
    SoloWake,
    /// Structured findings protocol and presentation.
    ReviewSeverityMinor,
    /// Structured findings protocol and presentation.
    ReviewSeverityMajor,
    /// Structured findings protocol and presentation.
    ReviewSeverityBlocker,
    /// One open or closed finding as an entry of the findings comment.
    ReviewFindingEntry,
    /// The findings comment: its counters and its entries.
    ReviewFindingsList,
    /// The `<details>` block that folds the closed findings of the findings comment.
    ReviewFindingsClosed,
    /// Structured findings protocol and presentation.
    ReviewOpenFinding,
    /// Structured findings protocol and presentation.
    ReviewOpenFindings,
    /// The human's answers given to the round's members, shown to reviewers and verifiers.
    ReviewHumanAnswers,
    /// One answered question from the round, listed inside [`Self::ReviewHumanAnswers`].
    ReviewHumanAnswer,
    /// Structured findings protocol and presentation.
    ReviewFindingsInvalid,
    /// The notification that a reviewer gave no verdict.
    NoticeNoVerdict,
    /// The notification that a reviewer was refused by its provider and replaced.
    NoticeReviewerChanged,
    /// The notification that a reviewer waits for its provider and no other is free.
    NoticeReviewerWaits,
    /// Retain an unsuccessful opinion assignment in the human notice.
    OpinionAttemptFailed,
    /// Retain an unsuccessful opinion assignment in the human notice.
    OpinionAttemptNoStatus,
    /// Retain an unsuccessful opinion assignment in the human notice.
    OpinionAttemptMissingReport,
    /// Retain an unsuccessful opinion assignment in the human notice.
    OpinionAttemptSilent,
    /// Retain an unsuccessful opinion assignment in the human notice.
    OpinionAttemptInterrupted,
    /// An unanswered opinion exhausted its automatic replacements.
    NoticeOpinion,
    /// The notification that the reviewers still ask for changes and the human has to decide.
    NoticeDecision,
    /// Startup warning when disjoint verifier groups cannot be guaranteed.
    NoticeReviewRotation,
    /// The notification that a pull request was merged.
    NoticeMerged,
    /// The notification that a check after the merge of a pull request failed or timed out.
    NoticeStageFailed,
}

impl AutopilotPrompt {
    /// Every text of the catalog.
    pub const ALL: &'static [Self] = &[
        Self::DeliveryRefused,
        Self::ReviewOpinionRequest,
        Self::WaitMerge,
        Self::WaitGate,
        Self::WaitWorker,
        Self::WaitQueued,
        Self::WaitBehind,
        Self::WaitProvider,
        Self::WaitResume,
        Self::WaitResumeUndated,
        Self::WaitUnpause,
        Self::WaitUnpauseUndated,
        Self::WaitOwned,
        Self::WaitOwnedUndated,
        Self::WaitOwnerLead,
        Self::WaitOwnerHuman,
        Self::WaitOwnerReviewers,
        Self::WaitOwnerHarness,
        Self::WaitReview,
        Self::WaitInvestigator,
        Self::WaitSecurityChecker,
        Self::WaitSecurity,
        Self::WaitOpinion,
        Self::WaitHuman,
        Self::WaitCorrection,
        Self::WaitNothing,
        Self::WaitNothingWake,
        Self::ReviewFixNoCommit,
        Self::ReviewFixNoCommitReason,
        Self::ReviewFixNoCommitUndone,
        Self::NoticeHandoverHeld,
        Self::ReviewOpinionCorrection,
        Self::ReviewOpinionOffer,
        Self::ReviewOpinionResult,
        Self::ReviewOpinionConfirmed,
        Self::ReviewResponseOpinion,
        Self::PrTitle,
        Self::PrBody,
        Self::PrBodyItem,
        Self::PrBodyExpected,
        Self::PrBodyChecks,
        Self::PrUpdate,
        Self::StageFinding,
        Self::StageQuestion,
        Self::PrSize,
        Self::PrAllowedBeforehand,
        Self::PrAllowedByTheHuman,
        Self::PrUnpushedBase,
        Self::PrWorkerSteps,
        Self::PrReturnedSteps,
        Self::PrSplit,
        Self::PrMergeConflict,
        Self::MergeConflictRelease,
        Self::PrMergeConflictAsk,
        Self::PrReleaseRevertConflict,
        Self::PrGate,
        Self::PrGateRetry,
        Self::BaseGateFailed,
        Self::PrNoLead,
        Self::PrLeadInstructions,
        Self::ReviewGate,
        Self::ReviewGateMissing,
        Self::PublishFailed,
        Self::RewrittenBranch,
        Self::NoticePublishQuestion,
        Self::GateNotPassed,
        Self::GateTestCensusMismatch,
        Self::BranchNotJoined,
        Self::ForeignCommits,
        Self::TeamAsleep,
        Self::NoticeTeamAsleep,
        Self::NoticeMemberStuck,
        Self::NoticeStandingItem,
        Self::MemberWorkLacks,
        Self::NoticeMemberWorkLeft,
        Self::NoticeApproved,
        Self::NoticePublishFailed,
        Self::NoticeResponseRefused,
        Self::NoticeReportRefused,
        Self::NoticeSecurity,
        Self::NoticeMergeFailed,
        Self::NoticeGithubRefused,
        Self::NoticeWaitNothing,
        Self::NoticeClosed,
        Self::ReviewRequest,
        Self::ReviewPart,
        Self::ReviewPartNone,
        Self::ReviewIndependent,
        Self::ReviewVerification,
        Self::ReviewVerificationChanges,
        Self::ReviewVerificationRewritten,
        Self::ReviewComment,
        Self::ReviewVerdictApprove,
        Self::ReviewVerdictRequestChanges,
        Self::SecurityReviewComment,
        Self::SecurityVerdictPass,
        Self::SecurityVerdictBlock,
        Self::SecurityVerdictAskHuman,
        Self::ReviewFixPass,
        Self::ReviewMemberFix,
        Self::ReviewMemberFixPerItem,
        Self::ReviewExplanationVote,
        Self::ReviewExplanation,
        Self::ReviewDisputes,
        Self::ReviewResponseInvalid,
        Self::ReviewMistakeVerdict,
        Self::ReviewMistakeMalformed,
        Self::ReviewMistakeAfterFindings,
        Self::ReviewMistakeMissing,
        Self::ReviewMistakeForbidden,
        Self::ReviewMistakeAfterStatus,
        Self::ReviewMistakeDuplicate,
        Self::ReviewMistakeUnknown,
        Self::ReviewRaiseMajor,
        Self::ReviewRaiseBlocker,
        Self::ReviewVerifierPending,
        Self::ReviewVerifierResolved,
        Self::ReviewResponseForm,
        Self::ReviewVerifierAnswer,
        Self::ReviewAnswerDiagnostic,
        Self::ReviewAnswerDiagnosticUnnumbered,
        Self::ReviewResponseUnnumbered,
        Self::ReviewResponseNumbers,
        Self::ReviewResponseExplain,
        Self::ReviewResponseFixed,
        Self::ReviewResponseAccepted,
        Self::ReviewFixResponse,
        Self::ReviewFixPassOpen,
        Self::ReviewFixPassFile,
        Self::ReviewFixPassOtherBranch,
        Self::ReviewOffBranch,
        Self::ReviewFinding,
        Self::ReviewAskHuman,
        Self::ReviewVerdictMissing,
        Self::SecurityRequest,
        Self::SecurityQuestion,
        Self::SecurityVerdictMissing,
        Self::SoloWake,
        Self::ReviewSeverityMinor,
        Self::ReviewSeverityMajor,
        Self::ReviewSeverityBlocker,
        Self::ReviewFindingEntry,
        Self::ReviewFindingsList,
        Self::ReviewFindingsClosed,
        Self::ReviewOpenFinding,
        Self::ReviewOpenFindings,
        Self::ReviewHumanAnswers,
        Self::ReviewHumanAnswer,
        Self::ReviewFindingsInvalid,
        Self::NoticeNoVerdict,
        Self::NoticeReviewerChanged,
        Self::NoticeReviewerWaits,
        Self::OpinionAttemptFailed,
        Self::OpinionAttemptNoStatus,
        Self::OpinionAttemptMissingReport,
        Self::OpinionAttemptSilent,
        Self::OpinionAttemptInterrupted,
        Self::NoticeOpinion,
        Self::NoticeDecision,
        Self::NoticeReviewRotation,
        Self::NoticeMerged,
        Self::NoticeStageFailed,
    ];

    /// Where the text is, who reads it and which variables it uses.
    #[must_use]
    pub const fn spec(self) -> PromptSpec {
        let (path, variables) = self.definition();
        let audience = if matches!(
            self,
            Self::NoticeHandoverHeld
                | Self::NoticeTeamAsleep
                | Self::NoticeMemberStuck
                | Self::NoticeStandingItem
                | Self::NoticeMemberWorkLeft
                | Self::NoticeApproved
                | Self::NoticeResponseRefused
                | Self::NoticeReportRefused
                | Self::NoticeSecurity
                | Self::NoticePublishFailed
                | Self::NoticePublishQuestion
                | Self::NoticeMergeFailed
                | Self::NoticeGithubRefused
                | Self::NoticeWaitNothing
                | Self::NoticeClosed
                | Self::NoticeNoVerdict
                | Self::NoticeReviewerChanged
                | Self::NoticeReviewerWaits
                | Self::NoticeOpinion
                | Self::NoticeDecision
                | Self::NoticeReviewRotation
                | Self::NoticeMerged
                | Self::NoticeStageFailed
        ) {
            Audience::Human
        } else {
            Audience::Model
        };
        PromptSpec::new(path, audience, variables)
    }

    /// The path, audience and variables of this text.
    const fn definition(self) -> (&'static str, &'static [&'static str]) {
        (self.path(), self.variables())
    }

    /// The catalog file of this text.
    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive arm per catalog text keeps paths auditable together"
    )]
    const fn path(self) -> &'static str {
        match self {
            Self::DeliveryRefused => "harness/pr/delivery-refused.md",
            Self::WaitMerge => "harness/pr/wait-merge.md",
            Self::WaitNothing => "harness/pr/wait-nothing.md",
            Self::WaitNothingWake => "harness/pr/wait-nothing-wake.md",
            Self::WaitCorrection => "harness/pr/wait-correction.md",
            Self::WaitHuman => "harness/pr/wait-human.md",
            Self::WaitOpinion => "harness/pr/wait-opinion.md",
            Self::WaitInvestigator => "harness/pr/wait-investigator.md",
            Self::WaitReview => "harness/pr/wait-review.md",
            Self::WaitSecurityChecker => "harness/pr/wait-security-checker.md",
            Self::WaitSecurity => "harness/pr/wait-security.md",
            Self::WaitWorker => "harness/pr/wait-worker.md",
            Self::WaitGate => "harness/pr/wait-gate.md",
            Self::WaitQueued => "harness/pr/wait-queued.md",
            Self::WaitBehind => "harness/pr/wait-behind.md",
            Self::WaitProvider => "harness/pr/wait-provider.md",
            Self::WaitResume => "harness/pr/wait-resume.md",
            Self::WaitResumeUndated => "harness/pr/wait-resume-undated.md",
            Self::WaitUnpause => "harness/pr/wait-unpause.md",
            Self::WaitUnpauseUndated => "harness/pr/wait-unpause-undated.md",
            Self::WaitOwned => "harness/pr/wait-owned.md",
            Self::WaitOwnedUndated => "harness/pr/wait-owned-undated.md",
            Self::WaitOwnerLead => "harness/pr/wait-owner-lead.md",
            Self::WaitOwnerHuman => "harness/pr/wait-owner-human.md",
            Self::WaitOwnerReviewers => "harness/pr/wait-owner-reviewers.md",
            Self::WaitOwnerHarness => "harness/pr/wait-owner-harness.md",
            Self::ReviewFixNoCommit => "harness/review/fix-no-commit.md",
            Self::ReviewFixNoCommitReason => "harness/review/fix-no-commit-reason.md",
            Self::ReviewFixNoCommitUndone => "harness/review/fix-no-commit-undone.md",
            Self::NoticeHandoverHeld => "harness/pr/notice-handover-held.md",
            Self::ReviewOpinionRequest => "harness/review/opinion-request.md",
            Self::ReviewOpinionCorrection => "harness/review/opinion-correction.md",
            Self::ReviewOpinionOffer => "harness/review/opinion-offer.md",
            Self::ReviewOpinionResult => "harness/review/opinion-result.md",
            Self::ReviewOpinionConfirmed => "harness/review/opinion-confirmed.md",
            Self::ReviewResponseOpinion => "harness/review/response-opinion.md",
            Self::PrTitle => "harness/pr/title.md",
            Self::PrBody => "harness/pr/body.md",
            Self::PrBodyItem => "harness/pr/body-item.md",
            Self::PrBodyExpected => "harness/pr/body-expected.md",
            Self::PrBodyChecks => "harness/pr/body-checks.md",
            Self::PrUpdate => "harness/pr/update.md",
            Self::StageFinding => "harness/pr/stage-finding.md",
            Self::StageQuestion => "harness/pr/stage-question.md",
            Self::PrSize => "harness/pr/size.md",
            Self::PrAllowedBeforehand => "harness/pr/allowed-beforehand.md",
            Self::PrAllowedByTheHuman => "harness/pr/allowed-by-the-human.md",
            Self::PrUnpushedBase => "harness/pr/unpushed-base.md",
            Self::PrWorkerSteps => "harness/pr/worker-steps.md",
            Self::PrReturnedSteps => "harness/pr/returned-steps.md",
            Self::PrSplit => "harness/pr/split.md",
            Self::PrMergeConflict => "harness/pr/merge-conflict.md",
            Self::MergeConflictRelease => "harness/pr/merge-conflict-release.md",
            Self::PrMergeConflictAsk => "harness/pr/merge-conflict-ask.md",
            Self::PrReleaseRevertConflict => "harness/pr/release-revert-conflict.md",
            Self::PublishFailed => "harness/pr/publish-failed.md",
            Self::RewrittenBranch => "harness/pr/rewritten-branch.md",
            Self::NoticePublishQuestion => "harness/pr/notice-publish-question.md",
            Self::PrGate => "harness/pr/gate.md",
            Self::PrGateRetry => "harness/pr/gate-retry.md",
            Self::BaseGateFailed => "harness/pr/base-gate-failed.md",
            Self::PrNoLead => "harness/pr/no-lead.md",
            Self::PrLeadInstructions => "harness/pr/lead-description.md",
            Self::ReviewGate => "harness/review/gate.md",
            Self::ReviewGateMissing => "harness/review/gate-missing.md",
            Self::GateNotPassed => "harness/pr/gate-not-passed.md",
            Self::GateTestCensusMismatch => "harness/pr/gate-test-census-mismatch.md",
            Self::BranchNotJoined => "harness/pr/branch-not-joined.md",
            Self::ForeignCommits => "harness/pr/foreign-commits.md",
            Self::TeamAsleep => "harness/pr/team-asleep.md",
            Self::NoticeTeamAsleep => "harness/pr/notice-team-asleep.md",
            Self::NoticeMemberStuck => "harness/pr/notice-member-stuck.md",
            Self::NoticeStandingItem => "harness/pr/notice-standing-item.md",
            Self::MemberWorkLacks => "harness/pr/member-work-lacks.md",
            Self::NoticeMemberWorkLeft => "harness/pr/notice-member-work-left.md",
            Self::NoticeApproved => "harness/pr/notice-approved.md",
            Self::NoticePublishFailed => "harness/pr/notice-publish-failed.md",
            Self::NoticeResponseRefused => "harness/pr/notice-response-refused.md",
            Self::NoticeReportRefused => "harness/review/notice-report-refused.md",
            Self::NoticeSecurity => "harness/review/notice-security.md",
            Self::NoticeMergeFailed => "harness/pr/notice-merge-failed.md",
            Self::NoticeGithubRefused => "harness/pr/notice-github-refused.md",
            Self::NoticeWaitNothing => "harness/pr/notice-wait-nothing.md",
            Self::NoticeClosed => "harness/pr/notice-closed.md",
            Self::NoticeMerged => "harness/pr/notice-merged.md",
            Self::NoticeStageFailed => "harness/pr/notice-stage-failed.md",
            Self::ReviewRequest => "harness/review/request.md",
            Self::ReviewPart => "harness/review/part.md",
            Self::ReviewPartNone => "harness/review/part-none.md",
            Self::ReviewVerification => "harness/review/verification.md",
            Self::ReviewVerificationChanges => "harness/review/verification-changes.md",
            Self::ReviewVerificationRewritten => "harness/review/verification-rewritten.md",
            Self::ReviewIndependent => "harness/review/independent.md",
            Self::ReviewComment => "harness/review/comment.md",
            Self::ReviewVerdictApprove => "harness/review/verdict-approve.md",
            Self::SecurityReviewComment => "harness/review/security-comment.md",
            Self::SecurityVerdictPass => "harness/review/security-verdict-pass.md",
            Self::SecurityVerdictBlock => "harness/review/security-verdict-block.md",
            Self::SecurityVerdictAskHuman => "harness/review/security-verdict-ask-human.md",
            Self::ReviewVerdictRequestChanges => "harness/review/verdict-request-changes.md",
            Self::ReviewMemberFix => "harness/review/member-fix.md",
            Self::ReviewMemberFixPerItem => "harness/review/member-fix-per-item.md",
            Self::ReviewFixPass => "harness/review/fix-pass.md",
            Self::ReviewFixResponse => "harness/review/fix-response.md",
            Self::ReviewFixPassOpen => "harness/review/fix-pass-open.md",
            Self::ReviewFixPassFile => "harness/review/fix-pass-file.md",
            Self::ReviewFixPassOtherBranch => "harness/review/fix-pass-other-branch.md",
            Self::ReviewOffBranch => "harness/review/off-branch.md",
            Self::ReviewResponseNumbers => "harness/review/response-numbers.md",
            Self::ReviewResponseExplain => "harness/review/response-explain.md",
            Self::ReviewResponseFixed => "harness/review/response-fixed.md",
            Self::ReviewResponseAccepted => "harness/review/response-accepted.md",
            Self::ReviewResponseInvalid => "harness/review/response-invalid.md",
            Self::ReviewMistakeVerdict => "harness/review/mistake-verdict.md",
            Self::ReviewMistakeMalformed => "harness/review/mistake-malformed.md",
            Self::ReviewMistakeAfterFindings => "harness/review/mistake-after-findings.md",
            Self::ReviewMistakeMissing => "harness/review/mistake-missing.md",
            Self::ReviewMistakeForbidden => "harness/review/mistake-forbidden.md",
            Self::ReviewMistakeAfterStatus => "harness/review/mistake-after-status.md",
            Self::ReviewMistakeDuplicate => "harness/review/mistake-duplicate.md",
            Self::ReviewMistakeUnknown => "harness/review/mistake-unknown.md",
            Self::ReviewRaiseMajor => "harness/review/raise-major.md",
            Self::ReviewRaiseBlocker => "harness/review/raise-blocker.md",
            Self::ReviewVerifierPending => "harness/review/verifier-pending.md",
            Self::ReviewVerifierResolved => "harness/review/verifier-resolved.md",
            Self::ReviewResponseForm => "harness/review/response-form.md",
            Self::ReviewVerifierAnswer => "harness/review/verifier-answer.md",
            Self::ReviewAnswerDiagnostic => "harness/review/answer-diagnostic.md",
            Self::ReviewAnswerDiagnosticUnnumbered => "harness/review/answer-diagnostic-unnumbered.md",
            Self::ReviewResponseUnnumbered => "harness/review/response-unnumbered.md",
            Self::ReviewDisputes => "harness/review/disputes.md",
            Self::ReviewExplanation => "harness/review/explanation.md",
            Self::ReviewExplanationVote => "harness/review/explanation-vote.md",
            Self::ReviewFinding => "harness/review/finding.md",
            Self::ReviewAskHuman => "harness/review/ask-human.md",
            Self::ReviewFindingsInvalid => "harness/review/findings-invalid.md",
            Self::ReviewOpenFindings => "harness/review/open-findings.md",
            Self::ReviewOpenFinding => "harness/review/open-finding.md",
            Self::ReviewHumanAnswers => "harness/review/human-answers.md",
            Self::ReviewHumanAnswer => "harness/review/human-answer.md",
            Self::ReviewFindingEntry => "harness/review/findings-entry.md",
            Self::ReviewFindingsList => "harness/review/findings-list.md",
            Self::ReviewFindingsClosed => "harness/review/findings-closed.md",
            Self::ReviewSeverityBlocker => "harness/review/severity-blocker.md",
            Self::ReviewSeverityMajor => "harness/review/severity-major.md",
            Self::ReviewSeverityMinor => "harness/review/severity-minor.md",
            Self::ReviewVerdictMissing => "harness/review/verdict-missing.md",
            Self::SecurityRequest => "harness/review/security-request.md",
            Self::SecurityQuestion => "harness/review/security-question.md",
            Self::SecurityVerdictMissing => "harness/review/security-verdict-missing.md",
            Self::SoloWake => "harness/pr/solo-wake.md",
            Self::OpinionAttemptFailed => "harness/review/opinion-attempt-failed.md",
            Self::OpinionAttemptNoStatus => "harness/review/opinion-attempt-nostatus.md",
            Self::OpinionAttemptMissingReport => "harness/review/opinion-attempt-missingreport.md",
            Self::OpinionAttemptSilent => "harness/review/opinion-attempt-silent.md",
            Self::OpinionAttemptInterrupted => "harness/review/opinion-attempt-interrupted.md",
            Self::NoticeOpinion => "harness/review/notice-opinion.md",
            Self::NoticeNoVerdict => "harness/review/notice-no-verdict.md",
            Self::NoticeReviewerChanged => "harness/review/notice-reviewer-changed.md",
            Self::NoticeReviewerWaits => "harness/review/notice-reviewer-waits.md",
            Self::NoticeReviewRotation => "harness/review/notice-rotation.md",
            Self::NoticeDecision => "harness/review/notice-decision.md",
        }
    }

    /// The context required to render this text.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per text of the catalog; splitting the table would scatter the variables of a text from its path"
    )]
    const fn variables(self) -> &'static [&'static str] {
        match self {
            Self::DeliveryRefused => &["reason"],
            Self::WaitNothingWake => &["round", "item"],
            Self::NoticeWaitNothing => &["team", "round", "item"],
            Self::WaitMerge
            | Self::PrGateRetry
            | Self::PrNoLead
            | Self::ReviewFixNoCommitUndone
            | Self::WaitNothing
            | Self::WaitCorrection
            | Self::WaitHuman
            | Self::WaitOpinion
            | Self::WaitInvestigator
            | Self::WaitSecurityChecker
            | Self::WaitSecurity
            | Self::WaitReview
            | Self::WaitGate
            | Self::WaitWorker
            | Self::WaitQueued
            | Self::WaitOwnerLead
            | Self::WaitOwnerHuman
            | Self::WaitOwnerReviewers
            | Self::WaitOwnerHarness
            | Self::ReviewOpinionCorrection
            | Self::ReviewOpinionOffer
            | Self::ReviewResponseOpinion
            | Self::ReviewIndependent
            | Self::ReviewPartNone
            | Self::ReviewResponseNumbers
            | Self::ReviewResponseExplain
            | Self::ReviewResponseFixed
            | Self::ReviewResponseAccepted
            | Self::ReviewSeverityBlocker
            | Self::ReviewSeverityMajor
            | Self::ReviewSeverityMinor
            | Self::ReviewMistakeVerdict
            | Self::ReviewMistakeMalformed
            | Self::ReviewMistakeAfterFindings
            | Self::ReviewMistakeMissing
            | Self::ReviewMistakeForbidden
            | Self::ReviewMistakeAfterStatus
            | Self::ReviewMistakeDuplicate
            | Self::ReviewMistakeUnknown
            | Self::ReviewRaiseMajor
            | Self::ReviewRaiseBlocker
            | Self::ReviewVerifierPending
            | Self::ReviewVerifierResolved
            | Self::ReviewVerdictMissing
            | Self::ReviewMemberFixPerItem
            | Self::SoloWake => &[],
            Self::SecurityRequest => &["pr", "head", "base", "document", "item"],
            Self::SecurityQuestion => &["task", "pr", "head", "agent", "verdict", "findings"],
            Self::StageFinding => &["stage", "check", "commit", "outcome", "tail"],
            Self::StageQuestion => &["task", "stage", "pr", "commit", "checks", "findings"],
            Self::SecurityVerdictMissing => &["problem"],
            Self::ReviewFixNoCommit => &["branch", "tip", "sent", "limit"],
            Self::ReviewFixNoCommitReason => &["tip"],
            Self::NoticeHandoverHeld => &["team", "items", "reason", "rounds", "task"],
            Self::ReviewOpinionRequest => OPINION_REQUEST_VARIABLES,
            Self::ReviewOpinionResult => &["reviewer", "outcome", "evidence"],
            Self::ReviewOpinionConfirmed | Self::ReviewDisputes | Self::ReviewOpenFindings => &["findings"],
            Self::ReviewHumanAnswers => &["answers"],
            Self::ReviewHumanAnswer => &["task", "number", "question", "title", "verdict"],
            Self::PrTitle => &["item_ids", "item_titles"],
            Self::PrBody => &["team", "repo", "gate", "items"],
            Self::PrBodyItem => PR_ITEM_VARIABLES,
            Self::PrBodyExpected => &["expected"],
            Self::PrBodyChecks => &["checks"],
            Self::PrUpdate => &["head", "pass", "gate"],
            Self::PrSize => &["size"],
            Self::PrAllowedBeforehand => &["paths"],
            Self::PrAllowedByTheHuman => &["subjects"],
            Self::PrUnpushedBase => &["base", "count", "first", "subject"],
            Self::PrWorkerSteps | Self::PrReturnedSteps => &["steps"],
            Self::PrSplit => &["split"],
            Self::PrMergeConflict => &["pr", "base", "branch", "pass", "passes", "investigator_answer"],
            Self::MergeConflictRelease => &[
                "pr",
                "base",
                "branch",
                "pass",
                "passes",
                "investigator_answer",
                "whatsnew",
            ],
            Self::PublishFailed | Self::RewrittenBranch => &["branch", "reason"],
            Self::NoticePublishQuestion => &["task", "items", "branch", "reason"],
            Self::PrMergeConflictAsk => &["pr", "base", "passes"],
            Self::PrReleaseRevertConflict => &["pr", "release"],
            Self::PrGate | Self::ReviewGate => &["head", "finished", "result", "log"],
            Self::BaseGateFailed => &["pr", "base", "log"],
            Self::PrLeadInstructions => &["description_file"],
            Self::ReviewGateMissing => &["head"],
            Self::GateNotPassed => &["branch", "reason", "sent", "limit"],
            Self::GateTestCensusMismatch => &["branch", "listed", "ran", "skipped", "log", "sent", "limit"],
            Self::BranchNotJoined => BRANCH_VARIABLES,
            Self::ForeignCommits => &["branch", "base", "commits"],
            Self::TeamAsleep => &["team", "items", "minutes", "tasks", "woken", "limit"],
            Self::NoticeTeamAsleep => &["team", "items", "minutes", "tasks", "woken", "lead"],
            Self::NoticeMemberStuck => &["team", "member", "item", "minutes", "tasks", "lead"],
            Self::NoticeStandingItem => &["team", "item", "member", "task", "line"],
            Self::MemberWorkLacks => &["member", "branch", "worktree", "commits", "files", "snapshot"],
            Self::NoticeMemberWorkLeft => &["team", "item", "member", "task", "commits", "files", "outcome"],
            Self::NoticeApproved => &["team", "repo", "pr", "url"],
            Self::NoticePublishFailed => &["team", "items", "reason"],
            Self::NoticeResponseRefused | Self::NoticeReportRefused => {
                &["team", "items", "reason", "bounces", "task", "reviewer", "pr"]
            }
            Self::NoticeMergeFailed => &["team", "pr", "url", "reason"],
            Self::NoticeSecurity => &["team", "pr", "task", "reason"],
            Self::NoticeGithubRefused => &["team", "operation", "answer"],
            Self::NoticeClosed => &["team", "pr", "url"],
            Self::NoticeMerged => &["team", "pr", "url", "items"],
            Self::NoticeStageFailed => &["check", "pr", "team", "stage", "commit", "outcome", "log"],
            Self::ReviewRequest => &["team", "pr", "branch", "base", "head", "pass"],
            Self::ReviewPart => &["part", "title", "delivers", "checks", "merged", "open", "later"],
            Self::ReviewVerification => VERIFICATION_VARIABLES,
            Self::ReviewVerificationChanges => &["previous"],
            Self::ReviewVerificationRewritten => &["base"],
            Self::ReviewComment => &["reviewer", "client", "verdict", "pass", "commit", "report"],
            Self::ReviewVerdictApprove
            | Self::ReviewVerdictRequestChanges
            | Self::SecurityVerdictPass
            | Self::SecurityVerdictBlock
            | Self::SecurityVerdictAskHuman => &["icon"],
            Self::SecurityReviewComment => &["checker", "client", "verdict", "commit", "report"],
            Self::ReviewMemberFix => &["integration"],
            Self::ReviewFixPass | Self::ReviewFixResponse => FIX_PASS_VARIABLES,
            Self::ReviewFixPassOpen => &["pr", "pass"],
            Self::ReviewFixPassFile => &["path"],
            Self::ReviewFixPassOtherBranch => &["checked_out", "branch"],
            Self::ReviewOffBranch => &["branch", "checked_out"],
            Self::WaitBehind => &["agent", "team"],
            Self::WaitProvider => &["agent", "until"],
            Self::WaitResume | Self::WaitUnpause => &["task", "at"],
            Self::WaitResumeUndated | Self::WaitUnpauseUndated => &["task"],
            Self::WaitOwned => &["wait", "owner", "since"],
            Self::WaitOwnedUndated => &["wait", "owner"],
            Self::ReviewResponseInvalid => &["line", "number", "allowed"],
            Self::ReviewResponseForm | Self::ReviewVerifierAnswer => &["number", "allowed"],
            Self::ReviewAnswerDiagnostic => &["number", "source", "mistake", "forms"],
            Self::ReviewAnswerDiagnosticUnnumbered => &["source", "mistake", "forms"],
            Self::ReviewResponseUnnumbered => &["line"],
            Self::ReviewExplanation => &["status", "why", "votes"],
            Self::ReviewExplanationVote => &["reviewer", "status", "why"],
            Self::ReviewFinding => &["reviewer", "report"],
            Self::ReviewAskHuman => ASK_HUMAN_VARIABLES,
            Self::ReviewFindingsInvalid => &["line", "reason"],
            Self::ReviewOpenFinding => &["number", "severity", "rule", "place", "text", "check"],
            Self::ReviewFindingEntry => FINDING_ENTRY_VARIABLES,
            Self::ReviewFindingsList => &["blockers", "majors", "minors", "closed", "entries"],
            Self::ReviewFindingsClosed => &["count", "entries"],
            Self::OpinionAttemptFailed
            | Self::OpinionAttemptNoStatus
            | Self::OpinionAttemptMissingReport
            | Self::OpinionAttemptSilent
            | Self::OpinionAttemptInterrupted => OPINION_ATTEMPT_VARIABLES,
            Self::NoticeOpinion => OPINION_NOTICE_VARIABLES,
            Self::NoticeNoVerdict => &["reviewer", "pr", "task", "why"],
            Self::NoticeReviewerChanged => &["reviewer", "replacement", "pr", "task", "provider", "until"],
            Self::NoticeReviewerWaits => &["reviewer", "pr", "task", "provider", "until"],
            Self::NoticeReviewRotation => &["reviews"],
            Self::NoticeDecision => &["team", "pr", "passes", "additional_passes", "findings"],
        }
    }
}

/// Context supplied to an incremental verification request.
const VERIFICATION_VARIABLES: &[&str] = &[
    "team",
    "pr",
    "branch",
    "base",
    "head",
    "pass",
    "changes",
    "lead_message",
];
/// Context supplied when the review budget needs a human decision.
const ASK_HUMAN_VARIABLES: &[&str] = &[
    "pr",
    "passes",
    "additional_passes",
    "findings",
    "questions_file",
    "number",
    "task",
];

/// Context identifying an unsuccessful opinion assignment.
const OPINION_ATTEMPT_VARIABLES: &[&str] = &["investigator", "task"];
/// Context explaining the exhausted opinion request to the human.
const OPINION_NOTICE_VARIABLES: &[&str] = &["round", "number", "task", "attempts"];
/// Finding and reviewed head supplied to an independent investigator.
const OPINION_REQUEST_VARIABLES: &[&str] = &["number", "severity", "rule", "place", "text", "check", "reason", "head"];

/// Required context of this catalog entry.
const PR_ITEM_VARIABLES: &[&str] = &["item_id", "item_title", "item_description"];

/// Required context of this catalog entry.
const BRANCH_VARIABLES: &[&str] = &["branch", "missing", "sent", "limit"];

/// Required context of this catalog entry.
const FIX_PASS_VARIABLES: &[&str] = &["pr", "pass", "passes", "branch", "findings"];

/// Context identifying and explaining one review finding.
const FINDING_ENTRY_VARIABLES: &[&str] = &[
    "number", "severity", "rule", "place", "state", "reporter", "text", "note",
];
