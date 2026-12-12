//! The checks before a review, in the daemon: the reasons the team is given, the questions the human is asked and what
//! their answers mean.
//!
//! What the checks find is `agent_core::decide::checks`, what becomes of it is `agent_core::decide::round::Checking`; the
//! owner carries it out (`owner/rounds/checks.rs`). Nothing here reads a file or runs a process, but the texts, which come
//! from `prompts/harness/checks/`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::num::{NonZeroU32, TryFromIntError};
use std::path::Path;

use agent_core::decide::checks::commits::CommitNote;
use agent_core::decide::checks::markers::Marker;
use agent_core::decide::checks::{Issue, Lines, Subject, TestChange};
use agent_core::decide::round::AskReason;
use agent_core::ids::{TaskId, TeamId};
use agent_core::prompt::{ChecksPrompt, Variables, VariablesError};
use agent_core::questions::{ComposeError, Entry, EntryError, QuestionsFile, Verdict};
use agent_core::repo_path::RepoPath;
use agent_core::state::{CommitId, PrNumber};
use agent_runtime::checks_prompts::{ChecksPrompts, RenderChecksTextError};

/// The word with which the human allows what a question names; any case.
pub(super) const ALLOW_WORD: &str = "allow";

/// The word with which the human refuses what a question names.
pub(super) const REFUSE_WORD: &str = "refuse";

/// How many times the lead is woken to put the question to the human before the human is told directly that it did not.
pub(super) const MAX_RELAYS: u32 = 2;

/// Why a text of the checks cannot be made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ChecksTextError {
    /// A text cannot be rendered.
    #[error("cannot render a text of the checks")]
    Render(#[from] RenderChecksTextError),
    /// A variable name of the program is not valid.
    #[error("a variable of a text is not valid")]
    Variable(#[from] VariablesError),
    /// A question cannot be made of the texts.
    #[error("a question of the checks cannot be made")]
    Entry(#[from] EntryError),
    /// The questions file cannot be made of the questions.
    #[error("the questions file of the checks cannot be made")]
    Compose(#[from] ComposeError),
    /// There are more questions than a file can number.
    #[error("the checks have more questions than a file can number")]
    Count(#[from] TryFromIntError),
    /// A grouped questions file is not completely and explicitly answered.
    #[error("the checks questions have invalid verdicts")]
    Answers(#[from] agent_core::questions::AnswersError),
}

/// How many digits of a commit ID name it in a text.
const SHORT_ID_LEN: usize = 7;

/// A commit ID as it is written in a text: its first digits.
fn short(id: &CommitId) -> String {
    id.as_str().chars().take(SHORT_ID_LEN).collect()
}

/// The reason of `issue`, as the team and the human are told it.
///
/// # Errors
/// [`ChecksTextError`].
pub(super) fn reason(texts: &ChecksPrompts, issue: &Issue) -> Result<String, ChecksTextError> {
    let (prompt, values) = match issue {
        Issue::TestChanged { path, how } => test_change_reason(path, how)?,
        Issue::RemovedTest { name } => (
            ChecksPrompt::IssueRemovedTest,
            Variables::new().with("name", name.as_str())?,
        ),
        Issue::ProtectedChanged { path, change } => (
            ChecksPrompt::IssueProtected,
            Variables::new()
                .with("path", path.as_str())?
                .with("change", change.to_string())?,
        ),
        Issue::RedTestEdited { path, red, edit } => (
            ChecksPrompt::IssueRedEdited,
            Variables::new()
                .with("path", path.as_str())?
                .with("red", short(red))?
                .with("edit", short(edit))?,
        ),
        Issue::NoTests => (ChecksPrompt::IssueNoTests, Variables::new()),
        Issue::CodeBeforeRed { commit } => (
            ChecksPrompt::IssueCodeBeforeRed,
            Variables::new().with("commit", short(commit))?,
        ),
        Issue::ReleaseFragmentMissing { fragment, whatsnew } => (
            ChecksPrompt::IssueReleaseFragmentMissing,
            Variables::new()
                .with("fragment", fragment.as_str())?
                .with("whatsnew", whatsnew.as_str())?,
        ),
        Issue::ReleaseFragmentInvalid { fragment, line, reason } => (
            ChecksPrompt::IssueReleaseFragmentInvalid,
            Variables::new()
                .with("fragment", fragment.as_str())?
                .with("line", line.to_string())?
                .with("reason", reason.to_string())?,
        ),
        Issue::ReleaseFragmentTags {
            fragment,
            missing,
            extra,
        } => (
            ChecksPrompt::IssueReleaseFragmentTags,
            Variables::new()
                .with("fragment", fragment.as_str())?
                .with("missing", tag_list(missing))?
                .with("extra", tag_list(extra))?,
        ),
        Issue::ReleaseFragmentWithoutCode { fragment } => (
            ChecksPrompt::IssueReleaseFragmentWithoutCode,
            Variables::new().with("fragment", fragment.as_str())?,
        ),
        Issue::ReleaseFileTouched { path } => (
            ChecksPrompt::IssueReleaseFileTouched,
            Variables::new().with("path", path.as_str())?,
        ),
        Issue::VersionNotRaised { dir, base, head } => (
            ChecksPrompt::IssueVersionNotRaised,
            Variables::new()
                .with("dir", dir.as_str())?
                .with("base", base.to_string())?
                .with("head", head.to_string())?
                .with("expected", base.raised().to_string())?,
        ),
        Issue::VersionRaisedWithoutChange { dir } => (
            ChecksPrompt::IssueVersionRaisedWithoutChange,
            Variables::new().with("dir", dir.as_str())?,
        ),
        Issue::Marker {
            path,
            marker,
            line,
            count,
        } => (
            match marker {
                Marker::SkipsTest => ChecksPrompt::IssueSkipsTest,
                Marker::SuppressesLint => ChecksPrompt::IssueSuppressesLint,
                Marker::ChecksUnderTest => ChecksPrompt::IssueChecksUnderTest,
                Marker::ExitsTheProcess => ChecksPrompt::IssueExitsTheProcess,
                Marker::HidesTests => ChecksPrompt::IssueHidesTests,
                Marker::BuildScript => ChecksPrompt::IssueBuildScript,
            },
            Variables::new()
                .with("path", path.as_str())?
                .with("line", line.to_string())?
                .with("count", count.to_string())?,
        ),
    };
    Ok(texts.render(prompt, &values)?.trim().to_owned())
}

/// The text and the variables of a change of the test file `path`.
fn test_change_reason(path: &RepoPath, how: &TestChange) -> Result<(ChecksPrompt, Variables), ChecksTextError> {
    Ok(match how {
        TestChange::Deleted => (
            ChecksPrompt::IssueTestDeleted,
            Variables::new().with("path", path.as_str())?,
        ),
        TestChange::Renamed { to } => (
            ChecksPrompt::IssueTestRenamed,
            Variables::new().with("path", path.as_str())?.with("to", to.as_str())?,
        ),
        TestChange::Edited { removed } => (
            ChecksPrompt::IssueTestEdited,
            Variables::new()
                .with("path", path.as_str())?
                .with("removed", removed.to_string())?,
        ),
        TestChange::ModeChanged => (
            ChecksPrompt::IssueTestMode,
            Variables::new().with("path", path.as_str())?,
        ),
        TestChange::EditedBinary => (
            ChecksPrompt::IssueTestBinary,
            Variables::new().with("path", path.as_str())?,
        ),
    })
}

/// The tags of one side of a difference, joined for a text; `none` when the side has no tag.
fn tag_list(tags: &[String]) -> String {
    if tags.is_empty() {
        "none".to_owned()
    } else {
        tags.join(", ")
    }
}

/// The reasons of `issues`, one on each line, each after a dash.
fn bullets<'a>(texts: &ChecksPrompts, issues: impl IntoIterator<Item = &'a Issue>) -> Result<String, ChecksTextError> {
    let lines: Vec<String> = issues
        .into_iter()
        .map(|issue| reason(texts, issue).map(|text| format!("- {text}")))
        .collect::<Result<_, _>>()?;
    Ok(lines.join("\n"))
}

/// What a subject is called in a list: the file, or the lack of tests.
pub(super) fn named(texts: &ChecksPrompts, subject: &Subject) -> Result<String, ChecksTextError> {
    Ok(match subject {
        Subject::Path(path) => format!("`{path}`"),
        Subject::RemovedTest { name } => format!("the test `{name}`"),
        Subject::NoTests => texts
            .render(ChecksPrompt::QuestionTitleNoTests, &Variables::new())?
            .trim()
            .to_owned(),
        Subject::CodeBeforeRed => texts
            .render(ChecksPrompt::QuestionTitleCodeBeforeRed, &Variables::new())?
            .trim()
            .to_owned(),
        Subject::Commit { commit, path } => format!("commit {} in `{path}`", short(commit)),
    })
}

/// What the lead is told when the checks send the round back as the `pass`-th of `passes`: every reason, and what the
/// human `refused`.
///
/// # Errors
/// [`ChecksTextError`].
pub(super) fn team_message(
    texts: &ChecksPrompts,
    pr: PrNumber,
    pass: NonZeroU32,
    passes: u32,
    issues: &[Issue],
    refused: &[Subject],
) -> Result<String, ChecksTextError> {
    let refused = if refused.is_empty() {
        String::new()
    } else {
        let subjects: Vec<String> = refused
            .iter()
            .map(|subject| named(texts, subject).map(|name| format!("- {name}")))
            .collect::<Result<_, _>>()?;
        let told = texts.render(
            ChecksPrompt::Refused,
            &Variables::new().with("subjects", subjects.join("\n"))?,
        )?;
        format!("\n{}\n", told.trim())
    };
    let values = Variables::new()
        .with("pr", pr.to_string())?
        .with("pass", pass.to_string())?
        .with("passes", passes.to_string())?
        .with("reasons", bullets(texts, issues)?)?
        .with("refused", refused)?;
    Ok(texts.render(ChecksPrompt::TeamPass, &values)?.trim_end().to_owned())
}

/// The questions the human is asked about the issues of a round, and what each is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Questions {
    /// The questions file: one question for each kind and judge, in first-seen order.
    pub(super) file: QuestionsFile,
    /// Every subject, once, in first-seen order; grouped membership is in the questions file.
    pub(super) subjects: Vec<Subject>,
}

/// The findings about commits a question is to ask about, and what the human already said about the item.
#[derive(Debug, Clone, Default)]
pub(super) struct CommitQuestion {
    /// The findings, each with what the human is shown about its commit: all of them are one question.
    pub(super) notes: Vec<CommitNote>,
    /// What the human allowed or refused for the item before; it is said in the question, not asked again.
    pub(super) before: Vec<Subject>,
}

/// The questions for the `issues` of the round of the team `team`, whose lead is `task`: one for each kind and judge. `reason` says
/// why the human is asked, and `passes` is what the team used.
///
/// # Errors
/// [`ChecksTextError`].
#[cfg(test)]
pub(super) fn questions(
    texts: &ChecksPrompts,
    team: &TeamId,
    task: &TaskId,
    issues: &[Issue],
    reason: AskReason,
    passes: u32,
) -> Result<Questions, ChecksTextError> {
    questions_with_commits(texts, team, task, issues, &CommitQuestion::default(), reason, passes)
}

/// The questions for the `issues` of the round and, as one more question, for the findings about commits of `commits`.
///
/// # Errors
/// [`ChecksTextError`].
pub(super) fn questions_with_commits(
    texts: &ChecksPrompts,
    team: &TeamId,
    task: &TaskId,
    issues: &[Issue],
    commits: &CommitQuestion,
    reason: AskReason,
    passes: u32,
) -> Result<Questions, ChecksTextError> {
    let mut grouped: Vec<Vec<&Issue>> = Vec::new();
    let mut subjects = Vec::new();
    let mut seen = HashSet::new();
    for issue in issues {
        let subject = issue.subject();
        if seen.insert(subject.clone()) {
            subjects.push(subject);
        }
        match grouped.iter_mut().find(|group| {
            group
                .first()
                .is_some_and(|known| known.kind() == issue.kind() && known.judge() == issue.judge())
        }) {
            Some(group) => group.push(issue),
            None => grouped.push(vec![issue]),
        }
    }
    let why = match reason {
        AskReason::OnlyTheHumanMayAllow => texts.render(ChecksPrompt::WhyOnlyHuman, &Variables::new())?,
        AskReason::PassesUsed => texts.render(
            ChecksPrompt::WhyPassesUsed,
            &Variables::new().with("passes", passes.to_string())?,
        )?,
    };
    let recommendation = texts.render(
        ChecksPrompt::QuestionRecommend,
        &Variables::new().with("refuse", REFUSE_WORD)?,
    )?;
    let mut entries = Vec::new();
    for (position, group) in grouped.iter().enumerate() {
        let group_subjects: Vec<Subject> = group.iter().map(|issue| issue.subject()).collect();
        let Some(subject) = group_subjects.first() else {
            continue;
        };
        let number = NonZeroU32::MIN.saturating_add(u32::try_from(position)?);
        let title = if group_subjects.len() > 1 {
            texts.render(
                ChecksPrompt::QuestionTitleGroup,
                &Variables::new().with("count", group_subjects.len().to_string())?,
            )?
        } else {
            match subject {
                Subject::Path(path) => texts.render(
                    ChecksPrompt::QuestionTitlePath,
                    &Variables::new().with("path", path.as_str())?,
                )?,
                Subject::RemovedTest { name } => texts.render(
                    ChecksPrompt::QuestionTitleRemovedTest,
                    &Variables::new().with("name", name.as_str())?,
                )?,
                Subject::NoTests | Subject::Commit { .. } => {
                    texts.render(ChecksPrompt::QuestionTitleNoTests, &Variables::new())?
                }
                Subject::CodeBeforeRed => texts.render(ChecksPrompt::QuestionTitleCodeBeforeRed, &Variables::new())?,
            }
        };
        let body = texts.render(
            ChecksPrompt::QuestionBody,
            &Variables::new()
                .with("why", why.trim())?
                .with("issues", bullets(texts, group.iter().copied())?)?
                .with("allow", ALLOW_WORD)?
                .with("refuse", REFUSE_WORD)?,
        )?;
        entries.push(
            Entry::new(number, title.trim())?
                .with_body(body.trim())?
                .recommend(recommendation.trim())?
                .with_check_subjects(&group_subjects),
        );
    }
    if !commits.notes.is_empty() {
        let number = NonZeroU32::MIN.saturating_add(u32::try_from(entries.len())?);
        let (entry, finding_subjects) = commits_entry(texts, number, commits, why.trim(), recommendation.trim())?;
        for subject in finding_subjects {
            if seen.insert(subject.clone()) {
                subjects.push(subject);
            }
        }
        entries.push(entry);
    }
    let title = texts.render(
        ChecksPrompt::QuestionsTitle,
        &Variables::new()
            .with("team", team.as_str())?
            .with("task", task.as_str())?,
    )?;
    let mut file = QuestionsFile::new(title.trim(), entries)?;
    file.set_instructions(&texts.render(
        ChecksPrompt::QuestionsInstructions,
        &Variables::new().with("task", task.as_str())?,
    )?);
    Ok(Questions { file, subjects })
}

/// The question about the findings about commits of `commits`, numbered `number`, and the subjects it is about.
fn commits_entry(
    texts: &ChecksPrompts,
    number: NonZeroU32,
    commits: &CommitQuestion,
    why: &str,
    recommendation: &str,
) -> Result<(Entry, Vec<Subject>), ChecksTextError> {
    let finding_subjects: Vec<Subject> = commits.notes.iter().map(|note| note.finding.subject()).collect();
    let title = texts.render(
        ChecksPrompt::QuestionTitleCommits,
        &Variables::new().with("count", commits.notes.len().to_string())?,
    )?;
    let lines: Vec<String> = commits
        .notes
        .iter()
        .map(|note| commit_line(texts, note).map(|line| format!("- {line}")))
        .collect::<Result<_, _>>()?;
    let before = if commits.before.is_empty() {
        String::new()
    } else {
        let named: Vec<String> = commits
            .before
            .iter()
            .map(|subject| named(texts, subject).map(|name| format!("- {name}")))
            .collect::<Result<_, _>>()?;
        let told = texts.render(
            ChecksPrompt::QuestionBefore,
            &Variables::new().with("subjects", named.join("\n"))?,
        )?;
        format!("\n{}\n", told.trim())
    };
    let body = texts.render(
        ChecksPrompt::QuestionBodyCommits,
        &Variables::new()
            .with("why", why)?
            .with("commits", lines.join("\n"))?
            .with("before", before)?
            .with("allow", ALLOW_WORD)?
            .with("refuse", REFUSE_WORD)?,
    )?;
    let entry = Entry::new(number, title.trim())?
        .with_body(body.trim())?
        .recommend(recommendation)?
        .with_check_subjects(&finding_subjects);
    Ok((entry, finding_subjects))
}

/// What the human is told of one commit of the question about commits.
fn commit_line(texts: &ChecksPrompts, note: &CommitNote) -> Result<String, ChecksTextError> {
    let values = Variables::new()
        .with("commit", short(&note.finding.commit))?
        .with("subject", note.subject.as_str())?
        .with("author", note.author.as_str())?
        .with("path", note.finding.path.as_str())?
        .with("red", short(&note.finding.red))?;
    let (prompt, values) = match note.lines {
        Lines::Text { added, removed } => (
            ChecksPrompt::QuestionCommit,
            values
                .with("added", added.to_string())?
                .with("removed", removed.to_string())?,
        ),
        Lines::Binary => (ChecksPrompt::QuestionCommitBinary, values),
    };
    Ok(texts.render(prompt, &values)?.trim().to_owned())
}

/// What the human decided about the subjects of a questions file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Decisions {
    /// The subjects the human allowed.
    pub(super) allowed: Vec<Subject>,
    /// The subjects the human refused, or did not answer: only an explicit word allows.
    pub(super) refused: Vec<Subject>,
}

/// Whether the answer `verdict` allows: its first word is [`ALLOW_WORD`], in any case.
fn allows(verdict: &Verdict) -> bool {
    match verdict {
        Verdict::Accept => false,
        Verdict::Own(answer) => answer.as_str().split_whitespace().next().is_some_and(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .eq_ignore_ascii_case(ALLOW_WORD)
        }),
    }
}

/// What the human wrote in `file` about `subjects`, which the questions were made for in their order: the subject at
/// position `n` is question `n + 1`, wherever the question stands in the file. Only the word [`ALLOW_WORD`] allows: `ok`
/// accepts the recommendation, which is to refuse, and a question that has no verdict, or is not in the file, is
/// refused. A question of the file that names no subject is not looked at.
#[must_use]
pub(super) fn decisions(subjects: &[Subject], file: &QuestionsFile) -> Decisions {
    let mut decided = Decisions::default();
    // A subject past the last number a question can have has no question, and is refused.
    let mut numbers = std::iter::successors(Some(NonZeroU32::MIN), |number| number.checked_add(1));
    for subject in subjects {
        let verdict = numbers
            .next()
            .and_then(|number| file.entry(number))
            .and_then(Entry::verdict);
        if verdict.is_some_and(allows) {
            decided.allowed.push(subject.clone());
        } else {
            decided.refused.push(subject.clone());
        }
    }
    decided
}

/// Reads grouped explicit verdicts while preserving legacy per-file answers.
///
/// # Errors
/// [`ChecksTextError::Answers`] for an invalid grouped verdict.
pub(super) fn grouped_decisions(subjects: &[Subject], file: &QuestionsFile) -> Result<Decisions, ChecksTextError> {
    if !file.is_checks() {
        return Ok(decisions(subjects, file));
    }
    let allowed = file.allowed_check_subjects(subjects)?;
    let mut decided = Decisions::default();
    for subject in subjects {
        if allowed.contains(subject) {
            decided.allowed.push(subject.clone());
        } else {
            decided.refused.push(subject.clone());
        }
    }
    Ok(decided)
}

/// What the team and the human wrote in the `description` of a pull request: its lines without those the harness wrote
/// itself in `harness`, the description it makes for the same items, and with the blank lines it left behind made one. The
/// text of an item names files in passing; only what somebody added to the description discloses a file to the checks.
#[must_use]
pub(super) fn authored(description: &str, harness: &str) -> String {
    let written: HashSet<String> = harness
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(original_file_labels)
        .collect();
    let mut kept: Vec<&str> = Vec::new();
    for line in description
        .lines()
        .filter(|line| !written.contains(&original_file_labels(line.trim())))
    {
        // The text that was taken out leaves its blank lines behind: a run of them is one.
        if line.trim().is_empty() && kept.last().is_some_and(|last| last.trim().is_empty()) {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// Restores harness-authored file labels belonging to the publishing repository.
#[must_use]
pub(super) fn unlinked_harness_files_in_repository(description: &str, harness: &str, repository: &str) -> String {
    let written: HashSet<String> = harness.lines().map(str::trim).map(comparable_commit_labels).collect();
    let mut result = String::new();
    for line in description.split_inclusive('\n') {
        let original = original_labels(line, |part| {
            let (_, destination) = file_label_destination(part)?;
            let (url, _) = destination.split_once(')')?;
            let (published_repository, _) = published_file_target(url)?;
            if published_repository != repository {
                return None;
            }
            original_file_label(part)
        });
        // Only lines identifiable as harness text may have their generated destinations refreshed.
        if written.contains(&comparable_commit_labels(original.trim())) {
            result.push_str(&original);
        } else {
            result.push_str(line);
        }
    }
    result
}

/// Removes only the exact blob-link spelling produced by the repository file linker.
/// Publication commits may differ after a fix pass; the original item text still belongs to the harness.
fn original_file_labels(line: &str) -> String {
    original_labels(line, original_file_label)
}

/// Commit words accepted by the shared Markdown linker: abbreviations through a full SHA-1.
const COMMIT_WORD_LENGTHS: std::ops::RangeInclusive<usize> = 7..=40;

/// Normalizes generated commit labels only for identifying the original harness line.
fn comparable_commit_labels(line: &str) -> String {
    let normalized = original_labels(line, original_commit_label);
    let mut result = String::new();
    let mut remaining = normalized.as_str();
    while let Some((prefix, part)) = remaining.split_once('`') {
        result.push_str(prefix);
        let Some((span, tail)) = part.split_once('`') else {
            result.push('`');
            result.push_str(part);
            return result;
        };
        if COMMIT_WORD_LENGTHS.contains(&span.len()) && span.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            result.push_str(span);
        } else {
            result.push('`');
            result.push_str(span);
            result.push('`');
        }
        remaining = tail;
    }
    result.push_str(remaining);
    result
}

/// Replaces recognized generated references with their original labels.
fn original_labels<'a>(line: &'a str, mut recognize: impl FnMut(&'a str) -> Option<(Cow<'a, str>, &'a str)>) -> String {
    let mut result = String::new();
    let mut remaining = line;
    while let Some((prefix, part)) = remaining.split_once('[') {
        result.push_str(prefix);
        if let Some((label, tail)) = recognize(part) {
            result.push_str(&label);
            remaining = tail;
        } else {
            result.push('[');
            remaining = part;
        }
    }
    result.push_str(remaining);
    result
}

/// Recognizes the exact commit-link spelling without changing its publication destination.
fn original_commit_label(part: &str) -> Option<(Cow<'_, str>, &str)> {
    let (label, destination) = file_label_destination(part)?;
    let (url, tail) = destination.split_once(')')?;
    let (repository, revision) = url.rsplit_once("/commit/")?;
    if !repository.starts_with("https://github.com/") {
        return None;
    }
    // Invalid revisions identify ordinary author-written links, not generated commit references.
    let Ok(commit) = revision.parse::<agent_core::state::CommitId>() else {
        return None;
    };
    let generated = agent_core::commits::link_commits(label, repository, |word| {
        commit
            .as_str()
            .get(..word.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
            .then(|| commit.to_string())
    });
    (generated == format!("[{label}]({url})")).then_some((Cow::Borrowed(label), tail))
}

/// Finds the destination after a balanced label, protecting brackets inside code spans.
fn file_label_destination(part: &str) -> Option<(&str, &str)> {
    let mut depth = 0_u32;
    let mut code = false;
    let mut escaped = false;
    for (offset, ch) in part.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && !code {
            escaped = true;
            continue;
        }
        match ch {
            '`' => code = !code,
            '[' if !code => depth = depth.saturating_add(1),
            ']' if !code => {
                if depth == 0 {
                    let destination = part.get(offset..)?.strip_prefix("](")?;
                    return Some((part.get(..offset)?, destination));
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    None
}

/// Locates the blob route after the owner and repository; paths may themselves contain `blob`.
fn published_file_target(url: &str) -> Option<(&str, &str)> {
    let location = url.strip_prefix("https://github.com/")?;
    let (_owner, location) = location.split_once('/')?;
    let (_repository, route) = location.split_once('/')?;
    let target = route.strip_prefix("blob/")?;
    let repository = url.strip_suffix(route)?.strip_suffix('/')?;
    Some((repository, target))
}

/// Recognizes the file link by reconstructing it, retaining unrelated author-written links.
fn original_file_label(part: &str) -> Option<(Cow<'_, str>, &str)> {
    let (label, destination) = file_label_destination(part)?;
    let (url, tail) = destination.split_once(')')?;
    let (repository, target) = published_file_target(url)?;
    let (revision, _path) = target.split_once('/')?;
    // Invalid revisions identify ordinary author-written links, not generated file references.
    let Ok(commit) = revision.parse::<agent_core::state::CommitId>() else {
        return None;
    };
    let original = unescaped_file_label(label);
    let generated = agent_core::files::link_files(&original, repository, &commit, |_| true);
    (generated == format!("[{label}]({url})")).then_some((original, tail))
}

/// Decodes only escapes in bare labels; code spans keep literal filename characters.
fn unescaped_file_label(label: &str) -> Cow<'_, str> {
    if label.starts_with('`') || !label.contains('\\') {
        return Cow::Borrowed(label);
    }
    let mut decoded = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(escaped) = chars.next_if(|ch| matches!(ch, '[' | ']' | '\\'))
        {
            decoded.push(escaped);
        } else {
            decoded.push(ch);
        }
    }
    Cow::Owned(decoded)
}

/// What the lead is told to put the questions number `number` in `file` to the human.
///
/// # Errors
/// [`ChecksTextError`].
pub(super) fn relay(
    texts: &ChecksPrompts,
    task: &TaskId,
    number: NonZeroU32,
    file: &Path,
) -> Result<String, ChecksTextError> {
    let values = Variables::new()
        .with("questions_file", file.display().to_string())?
        .with("number", number.to_string())?
        .with("task", task.as_str())?;
    Ok(texts.render(ChecksPrompt::AskRelay, &values)?.trim_end().to_owned())
}

/// What the lead is told when the human answered the questions of the checks.
///
/// # Errors
/// [`ChecksTextError`].
pub(super) fn answered(texts: &ChecksPrompts) -> Result<String, ChecksTextError> {
    Ok(texts
        .render(ChecksPrompt::Answered, &Variables::new())?
        .trim_end()
        .to_owned())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod release_tests;
