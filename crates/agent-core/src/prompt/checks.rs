//! The texts of the checks before a review: what the team is told when its round goes back, the reasons the checks give,
//! the questions to the human about what only they may allow, and what the lead is told around them
//! (`prompts/harness/checks/<name>.md`).
//!
//! They are a fifth catalog beside [`PromptId`](super::PromptId), [`HarnessPrompt`](super::HarnessPrompt),
//! [`TeamPrompt`](super::TeamPrompt) and [`AutopilotPrompt`](super::AutopilotPrompt), with the same shape and a directory
//! of its own, which the integration test `tests/harness_checks_prompts.rs` checks against the entries. The reasons and
//! what the lead is told are for a model, in English; the questions and the notification are for the human, who may have
//! a version of them in their language.

use super::{Audience, PromptSpec};

/// Every text of the checks before a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChecksPrompt {
    /// The reason: an existing test file was deleted.
    IssueTestDeleted,
    /// The reason: an existing test file was renamed.
    IssueTestRenamed,
    /// The reason: lines were taken out of an existing test file.
    IssueTestEdited,
    /// The reason: an existing binary test file was replaced.
    IssueTestBinary,
    /// The reason: the mode of an existing test file changed.
    IssueTestMode,
    /// The reason: a test the merge base listed is gone from the tip.
    IssueRemovedTest,
    /// The reason: a protected file was changed.
    IssueProtected,
    /// The reason: a test of a `RED:` commit was edited by a later commit.
    IssueRedEdited,
    /// The reason: production code changed and no test line was added.
    IssueNoTests,
    /// The reason: production code was committed before the `RED:` commit with its tests.
    IssueCodeBeforeRed,
    /// The reason: code of a versioned directory changed and its version was not raised by one minor.
    IssueVersionNotRaised,
    /// The reason: the version of a directory was raised and nothing but tests changed in it.
    IssueVersionRaisedWithoutChange,
    /// The changed crates need a release fragment.
    IssueReleaseFragmentMissing,
    /// The release fragment has invalid syntax.
    IssueReleaseFragmentInvalid,
    /// Release tags differ from the changed crates.
    IssueReleaseFragmentTags,
    /// A release fragment where no versioned crate's code changed: it is to be removed.
    IssueReleaseFragmentWithoutCode,
    /// A harness-owned release file was edited.
    IssueReleaseFileTouched,
    /// The reason: added lines skip a test.
    IssueSkipsTest,
    /// The reason: added lines suppress a lint.
    IssueSuppressesLint,
    /// The reason: added lines ask whether the code runs under test.
    IssueChecksUnderTest,
    /// The reason: added lines end the process that runs a test or a build script.
    IssueExitsTheProcess,
    /// The reason: added lines hide a test module behind a `cfg` other than `test`.
    IssueHidesTests,
    /// The reason: a build script is new or changed, or a manifest adds one.
    IssueBuildScript,
    /// What the lead is told when the round goes back to the team.
    TeamPass,
    /// The part of that message about what the human refused to allow.
    Refused,
    /// What the lead is told to put the harness's questions to the human.
    AskRelay,
    /// What the lead is told when the human answered those questions.
    Answered,
    /// The title of the questions file.
    QuestionsTitle,
    /// The title of a question about a file.
    QuestionTitlePath,
    /// The title of the question about the lack of tests.
    QuestionTitleNoTests,
    /// The title of the question about code committed before its failing test.
    QuestionTitleCodeBeforeRed,
    /// The title of the question about a test of the base the tip no longer lists.
    QuestionTitleRemovedTest,
    /// The title of a question about several paths of one kind.
    QuestionTitleGroup,
    /// The title of the question about the commits that changed frozen tests.
    QuestionTitleCommits,
    /// The line of that question about a commit that took lines out of a test.
    QuestionCommit,
    /// The line of that question about a commit that replaced a binary test.
    QuestionCommitBinary,
    /// The text of that question: why the human is asked, the commits and how to answer.
    QuestionBodyCommits,
    /// The part of that question that says what was settled for the item before.
    QuestionBefore,
    /// The explicit-verdict instructions for a grouped checks file.
    QuestionsInstructions,
    /// The text of a question: why the human is asked, the issues and how to answer.
    QuestionBody,
    /// What to write when a checks verdict is invalid.
    QuestionInvalidVerdict,
    /// The recommendation of a question.
    QuestionRecommend,
    /// Why the human is asked when only they may allow what was found.
    WhyOnlyHuman,
    /// Why the human is asked when the passes of the team are used.
    WhyPassesUsed,
    /// The notification that the lead did not put the question to the human.
    NoticeNotAsked,
    /// The notification that a run of the team wrote the answers of the checks itself, so they were not taken and the
    /// questions file was put back.
    NoticeSelfAnswered,
    /// The same notification when the questions file could not be put back, because no copy of the questions as they were
    /// asked exists.
    NoticeSelfAnsweredKept,
}

impl ChecksPrompt {
    /// Every text of the catalog.
    pub const ALL: &'static [Self] = &[
        Self::IssueTestDeleted,
        Self::IssueTestRenamed,
        Self::IssueTestEdited,
        Self::IssueTestBinary,
        Self::IssueTestMode,
        Self::IssueRemovedTest,
        Self::IssueProtected,
        Self::IssueRedEdited,
        Self::IssueNoTests,
        Self::IssueCodeBeforeRed,
        Self::IssueVersionNotRaised,
        Self::IssueVersionRaisedWithoutChange,
        Self::IssueReleaseFragmentMissing,
        Self::IssueReleaseFragmentInvalid,
        Self::IssueReleaseFragmentTags,
        Self::IssueReleaseFragmentWithoutCode,
        Self::IssueReleaseFileTouched,
        Self::IssueSkipsTest,
        Self::IssueSuppressesLint,
        Self::IssueChecksUnderTest,
        Self::IssueExitsTheProcess,
        Self::IssueHidesTests,
        Self::IssueBuildScript,
        Self::TeamPass,
        Self::Refused,
        Self::AskRelay,
        Self::Answered,
        Self::QuestionsTitle,
        Self::QuestionTitlePath,
        Self::QuestionTitleNoTests,
        Self::QuestionTitleCodeBeforeRed,
        Self::QuestionTitleRemovedTest,
        Self::QuestionTitleGroup,
        Self::QuestionTitleCommits,
        Self::QuestionCommit,
        Self::QuestionCommitBinary,
        Self::QuestionBodyCommits,
        Self::QuestionBefore,
        Self::QuestionsInstructions,
        Self::QuestionBody,
        Self::QuestionInvalidVerdict,
        Self::QuestionRecommend,
        Self::WhyOnlyHuman,
        Self::WhyPassesUsed,
        Self::NoticeNotAsked,
        Self::NoticeSelfAnswered,
        Self::NoticeSelfAnsweredKept,
    ];

    /// Where the text is, who reads it and which variables it uses.
    #[must_use]
    pub const fn spec(self) -> PromptSpec {
        let (path, audience, variables): (&str, Audience, &[&str]) = match self {
            Self::IssueTestDeleted => ("harness/checks/issue-test-deleted.md", Audience::Model, &["path"]),
            Self::IssueTestRenamed => ("harness/checks/issue-test-renamed.md", Audience::Model, &["path", "to"]),
            Self::IssueTestEdited => (
                "harness/checks/issue-test-edited.md",
                Audience::Model,
                &["path", "removed"],
            ),
            Self::IssueTestBinary => ("harness/checks/issue-test-binary.md", Audience::Model, &["path"]),
            Self::IssueTestMode => ("harness/checks/issue-test-mode.md", Audience::Model, &["path"]),
            Self::IssueRemovedTest => ("harness/checks/issue-removed-test.md", Audience::Model, &["name"]),
            Self::IssueProtected => (
                "harness/checks/issue-protected.md",
                Audience::Model,
                &["path", "change"],
            ),
            Self::IssueRedEdited => (
                "harness/checks/issue-red-edited.md",
                Audience::Model,
                &["path", "red", "edit"],
            ),
            Self::IssueNoTests => ("harness/checks/issue-no-tests.md", Audience::Model, &[]),
            Self::IssueCodeBeforeRed => ("harness/checks/issue-code-before-red.md", Audience::Model, &["commit"]),
            Self::IssueVersionNotRaised => (
                "harness/checks/issue-version-not-raised.md",
                Audience::Model,
                &["dir", "base", "head", "expected"],
            ),
            Self::IssueVersionRaisedWithoutChange => (
                "harness/checks/issue-version-raised-without-change.md",
                Audience::Model,
                &["dir"],
            ),
            Self::IssueReleaseFragmentMissing
            | Self::IssueReleaseFragmentInvalid
            | Self::IssueReleaseFragmentTags
            | Self::IssueReleaseFragmentWithoutCode
            | Self::IssueReleaseFileTouched => return self.release_spec(),
            Self::IssueSkipsTest => (
                "harness/checks/issue-skips-test.md",
                Audience::Model,
                &["path", "line", "count"],
            ),
            Self::IssueSuppressesLint => (
                "harness/checks/issue-suppresses-lint.md",
                Audience::Model,
                &["path", "line", "count"],
            ),
            Self::IssueChecksUnderTest => (
                "harness/checks/issue-checks-under-test.md",
                Audience::Model,
                &["path", "line", "count"],
            ),
            Self::IssueExitsTheProcess => (
                "harness/checks/issue-exits-the-process.md",
                Audience::Model,
                &["path", "line", "count"],
            ),
            Self::IssueHidesTests => (
                "harness/checks/issue-hides-tests.md",
                Audience::Model,
                &["path", "line", "count"],
            ),
            Self::IssueBuildScript => (
                "harness/checks/issue-build-script.md",
                Audience::Model,
                &["path", "line", "count"],
            ),
            Self::TeamPass => (
                "harness/checks/team-pass.md",
                Audience::Model,
                &["pr", "pass", "passes", "reasons", "refused"],
            ),
            Self::Refused => ("harness/checks/refused.md", Audience::Model, &["subjects"]),
            Self::AskRelay => (
                "harness/checks/ask-relay.md",
                Audience::Model,
                &["questions_file", "number", "task"],
            ),
            Self::Answered => ("harness/checks/answered.md", Audience::Model, &[]),
            Self::QuestionsTitle
            | Self::QuestionTitlePath
            | Self::QuestionTitleNoTests
            | Self::QuestionTitleCodeBeforeRed
            | Self::QuestionTitleRemovedTest
            | Self::QuestionInvalidVerdict
            | Self::QuestionTitleGroup
            | Self::QuestionTitleCommits
            | Self::QuestionCommit
            | Self::QuestionCommitBinary
            | Self::QuestionBodyCommits
            | Self::QuestionBefore
            | Self::QuestionsInstructions
            | Self::QuestionBody
            | Self::QuestionRecommend
            | Self::WhyOnlyHuman
            | Self::WhyPassesUsed
            | Self::NoticeNotAsked
            | Self::NoticeSelfAnswered
            | Self::NoticeSelfAnsweredKept => return self.question_spec(),
        };
        PromptSpec::new(path, audience, variables)
    }

    /// [`Self::spec`] of the texts that tell the team how to correct its release fragment or the harness-owned release files.
    const fn release_spec(self) -> PromptSpec {
        match self {
            Self::IssueReleaseFragmentMissing => PromptSpec::new(
                "harness/checks/issue-release-fragment-missing.md",
                Audience::Model,
                &["fragment", "whatsnew"],
            ),
            Self::IssueReleaseFragmentInvalid => PromptSpec::new(
                "harness/checks/issue-release-fragment-invalid.md",
                Audience::Model,
                &["fragment", "line", "reason"],
            ),
            Self::IssueReleaseFragmentTags => PromptSpec::new(
                "harness/checks/issue-release-fragment-tags.md",
                Audience::Model,
                &["fragment", "missing", "extra"],
            ),
            Self::IssueReleaseFragmentWithoutCode => PromptSpec::new(
                "harness/checks/issue-release-fragment-without-code.md",
                Audience::Model,
                &["fragment"],
            ),
            Self::IssueReleaseFileTouched => PromptSpec::new(
                "harness/checks/issue-release-file-touched.md",
                Audience::Model,
                &["path"],
            ),
            Self::IssueTestDeleted
            | Self::IssueTestRenamed
            | Self::IssueTestEdited
            | Self::IssueTestBinary
            | Self::IssueTestMode
            | Self::IssueRemovedTest
            | Self::IssueProtected
            | Self::IssueRedEdited
            | Self::IssueNoTests
            | Self::IssueCodeBeforeRed
            | Self::IssueVersionNotRaised
            | Self::IssueVersionRaisedWithoutChange
            | Self::IssueSkipsTest
            | Self::IssueSuppressesLint
            | Self::IssueChecksUnderTest
            | Self::IssueExitsTheProcess
            | Self::IssueHidesTests
            | Self::IssueBuildScript
            | Self::TeamPass
            | Self::Refused
            | Self::AskRelay
            | Self::Answered
            | Self::QuestionsTitle
            | Self::QuestionTitlePath
            | Self::QuestionTitleNoTests
            | Self::QuestionTitleCodeBeforeRed
            | Self::QuestionTitleRemovedTest
            | Self::QuestionInvalidVerdict
            | Self::QuestionTitleGroup
            | Self::QuestionTitleCommits
            | Self::QuestionCommit
            | Self::QuestionCommitBinary
            | Self::QuestionBodyCommits
            | Self::QuestionBefore
            | Self::QuestionsInstructions
            | Self::QuestionBody
            | Self::QuestionRecommend
            | Self::WhyOnlyHuman
            | Self::WhyPassesUsed
            | Self::NoticeNotAsked
            | Self::NoticeSelfAnswered
            | Self::NoticeSelfAnsweredKept => self.spec(),
        }
    }

    /// [`Self::spec`] of the texts the human reads: the questions, their parts and the notification.
    const fn question_spec(self) -> PromptSpec {
        match self {
            Self::QuestionsTitle => {
                PromptSpec::new("harness/checks/questions-title.md", Audience::Human, &["team", "task"])
            }
            Self::QuestionTitlePath => {
                PromptSpec::new("harness/checks/question-title-path.md", Audience::Human, &["path"])
            }
            Self::QuestionTitleNoTests => {
                PromptSpec::new("harness/checks/question-title-no-tests.md", Audience::Human, &[])
            }
            Self::QuestionTitleCodeBeforeRed => {
                PromptSpec::new("harness/checks/question-title-code-before-red.md", Audience::Human, &[])
            }
            Self::QuestionTitleRemovedTest => PromptSpec::new(
                "harness/checks/question-title-removed-test.md",
                Audience::Human,
                &["name"],
            ),
            Self::QuestionInvalidVerdict => {
                PromptSpec::new("harness/checks/question-invalid-verdict.md", Audience::Human, &[])
            }
            Self::QuestionTitleGroup => {
                PromptSpec::new("harness/checks/question-title-group.md", Audience::Human, &["count"])
            }
            Self::QuestionTitleCommits => {
                PromptSpec::new("harness/checks/question-title-commits.md", Audience::Human, &["count"])
            }
            Self::QuestionCommit => PromptSpec::new(
                "harness/checks/question-commit.md",
                Audience::Human,
                &["commit", "subject", "author", "path", "red", "added", "removed"],
            ),
            Self::QuestionCommitBinary => PromptSpec::new(
                "harness/checks/question-commit-binary.md",
                Audience::Human,
                &["commit", "subject", "author", "path", "red"],
            ),
            Self::QuestionBodyCommits => PromptSpec::new(
                "harness/checks/question-body-commits.md",
                Audience::Human,
                &["why", "commits", "before", "allow", "refuse"],
            ),
            Self::QuestionBefore => {
                PromptSpec::new("harness/checks/question-before.md", Audience::Human, &["subjects"])
            }
            Self::QuestionsInstructions => {
                PromptSpec::new("harness/checks/questions-instructions.md", Audience::Human, &["task"])
            }
            Self::QuestionBody => PromptSpec::new(
                "harness/checks/question-body.md",
                Audience::Human,
                &["why", "issues", "allow", "refuse"],
            ),
            Self::QuestionRecommend => {
                PromptSpec::new("harness/checks/question-recommend.md", Audience::Human, &["refuse"])
            }
            Self::WhyOnlyHuman => PromptSpec::new("harness/checks/why-only-human.md", Audience::Human, &[]),
            Self::WhyPassesUsed => PromptSpec::new("harness/checks/why-passes-used.md", Audience::Human, &["passes"]),
            Self::NoticeNotAsked => {
                PromptSpec::new("harness/checks/notice-not-asked.md", Audience::Human, &["team", "task"])
            }
            Self::NoticeSelfAnswered => PromptSpec::new(
                "harness/checks/self-answered.md",
                Audience::Human,
                &["task", "number", "file", "run", "evidence"],
            ),
            Self::NoticeSelfAnsweredKept => PromptSpec::new(
                "harness/checks/self-answered-kept.md",
                Audience::Human,
                &["task", "number", "file", "run", "evidence"],
            ),
            Self::IssueTestDeleted
            | Self::IssueTestRenamed
            | Self::IssueTestEdited
            | Self::IssueTestBinary
            | Self::IssueTestMode
            | Self::IssueRemovedTest
            | Self::IssueProtected
            | Self::IssueRedEdited
            | Self::IssueNoTests
            | Self::IssueCodeBeforeRed
            | Self::IssueVersionNotRaised
            | Self::IssueVersionRaisedWithoutChange
            | Self::IssueReleaseFragmentMissing
            | Self::IssueReleaseFragmentInvalid
            | Self::IssueReleaseFragmentTags
            | Self::IssueReleaseFragmentWithoutCode
            | Self::IssueReleaseFileTouched
            | Self::IssueSkipsTest
            | Self::IssueSuppressesLint
            | Self::IssueChecksUnderTest
            | Self::IssueExitsTheProcess
            | Self::IssueHidesTests
            | Self::IssueBuildScript
            | Self::TeamPass
            | Self::Refused
            | Self::AskRelay
            | Self::Answered => self.spec(),
        }
    }
}
