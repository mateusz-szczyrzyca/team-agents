//! What git says about a range of commits: where it starts, which files it changed, the commits in it and the lines it
//! added. The checks before a review read these and decide with no model (`agent_core::decide::checks`).
//!
//! Every list of files is read from a NUL-separated form of git's output, so that a path with any character but NUL is
//! read as it is; a path that is not valid text, or not a path of a repository, is an error. The messages of the
//! commits and the added lines are read as text with the bytes that are not UTF-8 replaced: only ASCII words and
//! markers are looked for in them.

use std::collections::{BTreeMap, HashMap, HashSet};

use agent_core::decide::checks::inline::inline_tests_start;
use agent_core::decide::checks::versions::{MANIFEST, package_version};
use agent_core::decide::checks::{
    AddedLine, Change, CommitFacts, CrateVersion, DirVersions, FileChange, InlineTest, Lines, RED_PREFIX, RoundFacts,
    TargetVersion, UnchangedLine, markers,
};
use agent_core::ids::BranchName;
use agent_core::repo_path::RepoPath;
use agent_core::state::CommitId;

use super::{Git, GitError, GitOperation, Reach, Revision, arg, failed, text, whole};
use crate::process::ExitReport;

/// The most bytes of the diff of one file that are read: a generated file of added lines may be long.
const MAX_PATCH_BYTES: u64 = 8 << 20;

/// How many lines of context git shows around each change to read a file whole: more than any file has lines that fit in
/// [`MAX_PATCH_BYTES`].
const WHOLE_FILE: u32 = 1 << 30;

/// The ID of the tree with no file, which every repository knows without holding it: what the first commit of a history
/// is compared with.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// What a commit message line's NUL-terminated record in `git log` has: the ID, the parents, the subject and the body.
const LOG_FIELDS: usize = 4;

/// What git says about a round: the [`RoundFacts`] without the pull request's description. They depend only on the two
/// commits, so they can be computed once per pair and kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoundGitFacts {
    /// The files that differ between the merge base and the head.
    pub files: Vec<FileChange>,
    /// The commits from the merge base to the head, oldest first: a commit comes after its parents.
    pub commits: Vec<CommitFacts>,
    /// The lines the round added to the files that have markers: by extension, or a Cargo manifest
    /// ([`markers::scans_file`]).
    pub added: Vec<AddedLine>,
    /// The files whose mode (an executable bit) differs between the merge base and the head, by their path at the head.
    pub mode_changed: Vec<RepoPath>,
    /// The `RED:` commits of the round that added lines to an inline `#[cfg(test)]` module of a Rust file.
    pub inline_tests: Vec<InlineTest>,
}

impl RoundGitFacts {
    /// The facts of the round with `description`, the pull request's, added.
    #[must_use]
    pub fn with_description(self, description: &str) -> RoundFacts {
        RoundFacts {
            files: self.files,
            commits: self.commits,
            added: self.added,
            description: description.to_owned(),
            mode_changed: self.mode_changed,
            inline_tests: self.inline_tests,
        }
    }
}

/// What the index is compared with to tell what a commit about to be made changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedAgainst {
    /// A commit: the parent of the commit about to be made.
    Commit(CommitId),
    /// Nothing: the commit about to be made has no parent.
    EmptyTree,
}

/// A commit on a branch that also belongs to another item's branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignCommit {
    /// The commit ID.
    pub commit: CommitId,
    /// The other item's branch that carries this commit.
    pub branch: BranchName,
    /// The commit's subject line.
    pub subject: String,
}

/// A merge commit on a branch that brought in a parent not on the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignMerge {
    /// The merge commit ID.
    pub commit: CommitId,
    /// A parent (other than the first) that is not an ancestor of the base.
    pub parent: CommitId,
    /// The merge commit's subject line.
    pub subject: String,
}

/// Commits on a branch that belong to another item or came from a non-base merge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Foreign {
    /// Commits in `base..tip` that are also in `base..other` for one of the other item branches.
    pub from_items: Vec<ForeignCommit>,
    /// Merge commits in `base..tip` with a non-first parent not an ancestor of `base`.
    pub merges: Vec<ForeignMerge>,
}

impl Foreign {
    /// Whether no foreign commits or non-base merges were found.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.from_items.is_empty() && self.merges.is_empty()
    }
}

/// How far another item has come: whether its branch is already published in a pull request of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtherStage {
    /// The item is still worked on: no pull request carries its branch yet.
    InWork,
    /// The item's branch is published in its own pull request.
    Published,
}

/// Another item's branch that a branch is checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherItem {
    /// The other item's branch.
    pub branch: BranchName,
    /// Whether that branch is published already.
    pub stage: OtherStage,
}

/// The branch whose commits are checked: its tip, and the head its own pull request already carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedTip {
    /// The tip that is about to be published.
    pub tip: CommitId,
    /// The head the branch's own pull request carries, `None` before the pull request is opened: its commits were
    /// checked when they were published and are this item's own.
    pub published: Option<CommitId>,
}

/// A commit with its whole message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMessage {
    /// The commit.
    pub id: CommitId,
    /// Its message, the subject and the body, without the line break git ends it with.
    pub message: String,
}

impl Git {
    /// The commits of `checked` that belong to another item, and its merges of anything but `base`.
    ///
    /// A commit of `base..tip` that is also in the whole `base..other` range of one of `others` is foreign, except:
    /// - a commit the branch's own pull request carries already (`checked.published`): it was checked when it was
    ///   published and is this item's own work;
    /// - every commit shared with an item still in work whose branch holds the whole tip: that item was built on this
    ///   one, or points at the same commit and comes later, so the commits are this item's. A published item never
    ///   gives way: what its pull request carries is its own.
    ///
    /// A merge commit of `base..tip` with a parent other than the first that is not an ancestor of `base` is foreign.
    ///
    /// # Errors
    /// [`GitError::TooManyCommits`] when `base..tip`, `base..<published>` or any `base..other` has more than
    /// [`GitLimits::max_commits`](super::GitLimits) commits; [`GitError::Failed`] when git refuses;
    /// [`GitError::Run`], [`GitError::OutputTooLong`], [`GitError::NotACommit`], [`GitError::NotUtf8`] and
    /// [`GitError::Unexpected`].
    pub async fn foreign_commits_of(
        &self,
        base: &Revision,
        checked: &CheckedTip,
        others: &[OtherItem],
    ) -> Result<Foreign, GitError> {
        let operation = GitOperation::Log;
        let tip = &checked.tip;
        let range = format!("{base}..{tip}");
        let one_more = self.limits.max_commits.saturating_add(1).to_string();
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("log"),
                    arg("--topo-order"),
                    arg("--reverse"),
                    arg("--max-count"),
                    arg(&one_more),
                    arg("--format=%H%x00%P%x00%s%x00"),
                    arg(&range),
                    arg("--"),
                ],
            )
            .await?;
        let commits = parse_commit_summaries(operation, whole(operation, &captured.stdout, self.limits)?)?;
        if commits.len() > self.limits.max_commits {
            return Err(GitError::TooManyCommits {
                limit: self.limits.max_commits,
            });
        }
        if commits.is_empty() {
            return Ok(Foreign::default());
        }

        let mut merges = Vec::new();
        for commit in &commits {
            for parent in commit.parents.iter().skip(1) {
                if !self.is_ancestor(&Revision::Commit(parent.clone()), base).await? {
                    merges.push(ForeignMerge {
                        commit: commit.id.clone(),
                        parent: parent.clone(),
                        subject: commit.subject.clone(),
                    });
                }
            }
        }

        let own: HashSet<CommitId> = match &checked.published {
            Some(published) => self.every_commit_of_range(base, published).await?.into_iter().collect(),
            None => HashSet::new(),
        };
        let by_id: HashMap<&CommitId, (usize, &str)> = commits
            .iter()
            .enumerate()
            .filter(|(_, commit)| !own.contains(&commit.id))
            .map(|(order, commit)| (&commit.id, (order, commit.subject.as_str())))
            .collect();
        let mut found: BTreeMap<usize, ForeignCommit> = BTreeMap::new();
        for other in others {
            let Some(other_tip) = self.branch_tip(&other.branch).await? else {
                continue;
            };
            let built_on_this = match other.stage {
                OtherStage::InWork => {
                    self.is_ancestor(&Revision::Commit(tip.clone()), &Revision::Commit(other_tip.clone()))
                        .await?
                }
                OtherStage::Published => false,
            };
            if built_on_this {
                continue;
            }
            for id in self.every_commit_of_range(base, &other_tip).await? {
                if let Some(&(order, subject)) = by_id.get(&id) {
                    found.entry(order).or_insert_with(|| ForeignCommit {
                        commit: id,
                        branch: other.branch.clone(),
                        subject: subject.to_owned(),
                    });
                }
            }
        }

        Ok(Foreign {
            from_items: found.into_values().collect(),
            merges,
        })
    }

    /// Commits in `base..tip` that belong to another item, and merge commits in `base..tip` with a parent other than
    /// the first that is not an ancestor of `base`: [`Git::foreign_commits_of`] for a branch not published yet,
    /// against `others` that are all still in work.
    ///
    /// # Errors
    /// As [`Git::foreign_commits_of`].
    pub async fn foreign_commits(
        &self,
        base: &Revision,
        tip: CommitId,
        others: &[BranchName],
    ) -> Result<Foreign, GitError> {
        let others: Vec<OtherItem> = others
            .iter()
            .map(|branch| OtherItem {
                branch: branch.clone(),
                stage: OtherStage::InWork,
            })
            .collect();
        self.foreign_commits_of(base, &CheckedTip { tip, published: None }, &others)
            .await
    }

    /// Every commit of `base..tip`, in no particular order: the whole range, through every parent of a merge.
    ///
    /// # Errors
    /// [`GitError::TooManyCommits`] when the range has more than [`GitLimits::max_commits`](super::GitLimits) commits;
    /// [`GitError::Failed`], [`GitError::Run`], [`GitError::OutputTooLong`], [`GitError::NotACommit`],
    /// [`GitError::NotUtf8`] and [`GitError::Unexpected`].
    async fn every_commit_of_range(&self, base: &Revision, tip: &CommitId) -> Result<Vec<CommitId>, GitError> {
        let operation = GitOperation::Log;
        let range = format!("{base}..{tip}");
        let one_more = self.limits.max_commits.saturating_add(1).to_string();
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("rev-list"),
                    arg("--max-count"),
                    arg(&one_more),
                    arg(&range),
                    arg("--"),
                ],
            )
            .await?;
        let ids = parse_rev_list(operation, whole(operation, &captured.stdout, self.limits)?)?;
        if ids.len() > self.limits.max_commits {
            return Err(GitError::TooManyCommits {
                limit: self.limits.max_commits,
            });
        }
        Ok(ids)
    }

    /// The commits after `base` up to `head`, oldest first, each with its whole message and none of the files it changed:
    /// what a look at the `Step:` trailers needs, without a git call for each commit. A bad byte of a message is replaced.
    ///
    /// # Errors
    /// [`GitError::TooManyCommits`] when the range has more than [`GitLimits::max_commits`](super::GitLimits);
    /// [`GitError::Failed`] when a commit is not in the repository; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotACommit`], [`GitError::NotUtf8`] and [`GitError::Unexpected`].
    pub async fn range_messages(&self, base: &CommitId, head: &CommitId) -> Result<Vec<CommitMessage>, GitError> {
        let operation = GitOperation::Log;
        let range = format!("{base}..{head}");
        let one_more = self.limits.max_commits.saturating_add(1).to_string();
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("log"),
                    arg("--topo-order"),
                    arg("--reverse"),
                    arg("--max-count"),
                    arg(&one_more),
                    arg("--format=%H%x00%B%x00"),
                    arg(&range),
                    arg("--"),
                ],
            )
            .await?;
        let messages = parse_messages(operation, whole(operation, &captured.stdout, self.limits)?)?;
        if messages.len() > self.limits.max_commits {
            return Err(GitError::TooManyCommits {
                limit: self.limits.max_commits,
            });
        }
        Ok(messages)
    }

    /// The files the index changes against `against`, as the commit that is about to be made changes them. A rename is
    /// a deletion and an addition. The index is the one of this process's environment (`GIT_INDEX_FILE` when a hook of
    /// `git commit -a` is run), which is what the commit is made of.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses; [`GitError::Unexpected`], [`GitError::NotUtf8`], [`GitError::NotAPath`],
    /// [`GitError::Run`] and [`GitError::OutputTooLong`] for what git prints or cannot do.
    pub async fn staged_changes(&self, against: &StagedAgainst) -> Result<Vec<FileChange>, GitError> {
        let operation = GitOperation::DiffIndex;
        let tree = match against {
            StagedAgainst::Commit(commit) => commit.to_string(),
            StagedAgainst::EmptyTree => EMPTY_TREE.to_owned(),
        };
        let args = [
            arg("diff-index"),
            arg("--cached"),
            arg("-r"),
            arg("-z"),
            arg("--no-renames"),
            arg("--no-ext-diff"),
            arg("--no-textconv"),
            arg("--raw"),
            arg("--numstat"),
            arg(&tree),
            arg("--"),
        ];
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        parse_tree_diff(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// The best common ancestor of two revisions: where a branch left its base.
    ///
    /// # Errors
    /// [`GitError::NoMergeBase`] when they have no commit in common; [`GitError::Failed`] when a revision names no
    /// commit; [`GitError::Run`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and [`GitError::NotACommit`].
    pub async fn merge_base(&self, first: &Revision, second: &Revision) -> Result<CommitId, GitError> {
        let operation = GitOperation::MergeBase;
        let (first, second) = (first.to_string(), second.to_string());
        let captured = self
            .run(operation, Reach::Local, &[arg("merge-base"), arg(&first), arg(&second)])
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => {}
            // Without `--is-ancestor`, 1 is git's answer for histories that share no commit.
            ExitReport::Exited { code: 1 } => return Err(GitError::NoMergeBase { first, second }),
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        text(operation, &captured.stdout)?
            .trim_end()
            .parse()
            .map_err(|source| GitError::NotACommit { operation, source })
    }

    /// The files that differ between `base` and `head`, as git prints them: a rename is one entry, with the lines it
    /// changed.
    ///
    /// # Errors
    /// [`GitError::Failed`] when a commit is not in the repository; [`GitError::Unexpected`], [`GitError::NotUtf8`]
    /// and [`GitError::NotARepoPath`] for output that is not what git prints; [`GitError::Run`] and
    /// [`GitError::OutputTooLong`].
    pub async fn range_changes(&self, base: &CommitId, head: &CommitId) -> Result<Vec<FileChange>, GitError> {
        let operation = GitOperation::Diff;
        let (base, head) = (base.to_string(), head.to_string());
        let mut listed = Vec::new();
        for format in ["--name-status", "--numstat"] {
            let args = [
                arg("diff"),
                arg(format),
                arg("-z"),
                arg("-M"),
                arg("--no-ext-diff"),
                arg("--no-textconv"),
                arg(&base),
                arg(&head),
                arg("--"),
            ];
            let captured = self.run_ok(operation, Reach::Local, &args).await?;
            listed.push(whole(operation, &captured.stdout, self.limits)?.to_vec());
        }
        match listed.as_slice() {
            [names, counts] => join_changes(
                operation,
                parse_name_status(operation, names)?,
                parse_numstat(operation, counts)?,
            ),
            _ => Err(GitError::Unexpected {
                operation,
                output: String::new(),
            }),
        }
    }

    /// The commits after `base` up to `head`, oldest first (a commit after its parents), each with its parents, its
    /// message and the files it changed against its first parent; a rename is a deletion and an addition. A merge has
    /// per-parent changes and, separately, resolution changes compared with the automatic merge.
    ///
    /// # Errors
    /// [`GitError::TooManyCommits`] when the range has more than [`GitLimits::max_commits`](super::GitLimits); the
    /// errors of [`Git::range_changes`].
    pub async fn range_commits(&self, base: &CommitId, head: &CommitId) -> Result<Vec<CommitFacts>, GitError> {
        let operation = GitOperation::Log;
        let range = format!("{base}..{head}");
        let one_more = self.limits.max_commits.saturating_add(1).to_string();
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("log"),
                    arg("--topo-order"),
                    arg("--reverse"),
                    arg("--max-count"),
                    arg(&one_more),
                    arg("--format=%H%x00%P%x00%s%x00%b%x00"),
                    arg(&range),
                    arg("--"),
                ],
            )
            .await?;
        let mut commits = parse_log(operation, whole(operation, &captured.stdout, self.limits)?)?;
        if commits.len() > self.limits.max_commits {
            return Err(GitError::TooManyCommits {
                limit: self.limits.max_commits,
            });
        }
        for commit in &mut commits {
            if commit.parents.len() > 1 {
                let mut against_each = Vec::with_capacity(commit.parents.len());
                for parent in &commit.parents {
                    against_each.push(self.commit_files(&commit.id, Some(parent)).await?);
                }
                commit.merge_files = against_each;
                commit.merge_own = self.merge_resolution_files(commit).await?;
            } else {
                commit.files = self.commit_files(&commit.id, None).await?;
            }
        }
        Ok(commits)
    }

    /// The name of the author of each of `commits`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when a commit is not in the repository; [`GitError::Unexpected`] and [`GitError::NotUtf8`]
    /// for output that is not what git prints; [`GitError::Run`] and [`GitError::OutputTooLong`].
    pub async fn commit_authors(&self, commits: &[CommitId]) -> Result<BTreeMap<CommitId, String>, GitError> {
        if commits.is_empty() {
            return Ok(BTreeMap::new());
        }
        let operation = GitOperation::Log;
        let ids: Vec<String> = commits.iter().map(ToString::to_string).collect();
        let mut args = vec![arg("log"), arg("--no-walk=unsorted"), arg("--format=%H%x00%an%x00")];
        args.extend(ids.iter().map(|id| arg(id)));
        args.push(arg("--"));
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        parse_authors(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// The lines added between `base` and `head` to each of `paths`, with their numbers in the file at `head`. A file
    /// that is binary, deleted or unchanged has none.
    ///
    /// # Errors
    /// The errors of [`Git::range_changes`].
    pub async fn range_added_lines(
        &self,
        base: &CommitId,
        head: &CommitId,
        paths: &[RepoPath],
    ) -> Result<Vec<AddedLine>, GitError> {
        let mut added = Vec::new();
        for path in paths {
            added.extend(self.added_in(base, head, path, None).await?);
        }
        Ok(added)
    }

    /// The lines of each of `paths` that were not changed between `base` and `head`, with their numbers in the file at
    /// `head`: all of them, so that an attribute is read whole whatever its length. A file that is binary, deleted or
    /// unchanged has none.
    ///
    /// # Errors
    /// The errors of [`Git::range_changes`], and [`GitError::OutputTooLong`] for a file whose diff is too long to be read
    /// whole: it cannot be checked, and is not cleared.
    pub async fn range_unchanged_lines(
        &self,
        base: &CommitId,
        head: &CommitId,
        paths: &[RepoPath],
    ) -> Result<Vec<UnchangedLine>, GitError> {
        let changes = self.range_changes(base, head).await?;
        let mut unchanged = Vec::new();
        for path in paths {
            let from = changes
                .iter()
                .find(|file| file.path == *path)
                .and_then(|file| match &file.change {
                    Change::Renamed { from } => Some(from),
                    Change::Added | Change::Modified | Change::Deleted => None,
                });
            unchanged.extend(self.patch_in(base, head, path, from, WHOLE_FILE).await?.unchanged);
        }
        Ok(unchanged)
    }

    /// What git says about the round from `base` to `head`: its files, its commits, the added lines of the files that
    /// have markers ([`markers::scans_file`]) and the files whose mode changed.
    ///
    /// # Errors
    /// The errors of [`Git::range_commits`] and [`Git::range_added_lines`].
    pub async fn round_git_facts(&self, base: &CommitId, head: &CommitId) -> Result<RoundGitFacts, GitError> {
        let files = self.range_changes(base, head).await?;
        let commits = self.range_commits(base, head).await?;
        let mut added = Vec::new();
        for file in &files {
            let scanned = markers::scans_file(&file.path) && file.puts_lines_in();
            if scanned && file.change != Change::Deleted {
                let from = match &file.change {
                    Change::Renamed { from } => Some(from),
                    Change::Added | Change::Modified | Change::Deleted => None,
                };
                added.extend(self.added_in(base, head, &file.path, from).await?);
            }
        }
        let inline_tests = self.inline_tests(&commits).await?;
        Ok(RoundGitFacts {
            files,
            commits,
            added,
            mode_changed: self.range_mode_changes(base, head).await?,
            inline_tests,
        })
    }

    /// The `RED:` commits of `commits` that added at least one line to the trailing `#[cfg(test)]` module of a Rust
    /// file. Commits without `RED:` cost no git call; merges and root commits are skipped.
    async fn inline_tests(&self, commits: &[CommitFacts]) -> Result<Vec<InlineTest>, GitError> {
        let mut found = Vec::new();
        for commit in commits {
            let [parent] = commit.parents.as_slice() else {
                continue;
            };
            if !commit.subject.starts_with(RED_PREFIX) {
                continue;
            }
            for file in &commit.files {
                if file.path.extension() != Some("rs") || !file.puts_lines_in() || file.change == Change::Deleted {
                    continue;
                }
                let source = self.show_file(&commit.id, &file.path).await?;
                let Some(start) = inline_tests_start(&source) else {
                    continue;
                };
                let from = match &file.change {
                    Change::Renamed { from } => Some(from),
                    Change::Added | Change::Modified | Change::Deleted => None,
                };
                let added = self.added_in(parent, &commit.id, &file.path, from).await?;
                if added.iter().any(|line| line.number >= start) {
                    found.push(InlineTest {
                        commit: commit.id.clone(),
                        path: file.path.clone(),
                    });
                }
            }
        }
        Ok(found)
    }

    /// Reads the contents of `path` at `commit` via `git show <commit>:<path>`.
    async fn show_file(&self, commit: &CommitId, path: &RepoPath) -> Result<String, GitError> {
        let operation = GitOperation::Show;
        let object = format!("{commit}:{path}");
        let mut showing = self.clone();
        showing.limits.max_output_bytes = showing.limits.max_output_bytes.max(MAX_PATCH_BYTES);
        let captured = showing
            .run_ok(
                operation,
                Reach::Local,
                &[arg("show"), arg("--end-of-options"), arg(&object)],
            )
            .await?;
        utf8(operation, whole(operation, &captured.stdout, showing.limits)?)
    }

    /// The facts the checks before a review decide from: the files, the commits, the added lines of the files that have
    /// markers ([`markers::scans_file`]), the files whose mode changed, and `description`, the pull request's.
    ///
    /// # Errors
    /// The errors of [`Git::range_commits`] and [`Git::range_added_lines`].
    pub async fn round_facts(
        &self,
        base: &CommitId,
        head: &CommitId,
        description: &str,
    ) -> Result<RoundFacts, GitError> {
        Ok(self.round_git_facts(base, head).await?.with_description(description))
    }

    /// The versions of the directories `dirs` at `base` and at `head`, in the order of `dirs`: each from the `[package]`
    /// of the directory's `Cargo.toml` in that commit, read with `git show`; none where the directory has no such file or
    /// its manifest declares no version of its own.
    ///
    /// # Errors
    /// [`GitError::Failed`] when a commit is not in the repository; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`] and [`GitError::NotARepoPath`].
    pub async fn crate_versions(
        &self,
        base: &CommitId,
        head: &CommitId,
        dirs: &[RepoPath],
    ) -> Result<Vec<DirVersions>, GitError> {
        let mut found = Vec::with_capacity(dirs.len());
        for dir in dirs {
            found.push(DirVersions {
                dir: dir.clone(),
                base: self.version_at(&Revision::Commit(base.clone()), dir).await?,
                head: self.version_at(&Revision::Commit(head.clone()), dir).await?,
            });
        }
        Ok(found)
    }

    /// The versions of the directories `dirs` at `target`, the tip of the target branch, in the order of `dirs`: what the
    /// round raises from when the target branch raised a version after the round's merge base.
    ///
    /// # Errors
    /// As [`Self::crate_versions`].
    pub async fn target_versions(&self, target: &Revision, dirs: &[RepoPath]) -> Result<Vec<TargetVersion>, GitError> {
        let mut found = Vec::with_capacity(dirs.len());
        for dir in dirs {
            found.push(TargetVersion {
                dir: dir.clone(),
                version: self.version_at(target, dir).await?,
            });
        }
        Ok(found)
    }

    /// The version that the `Cargo.toml` of `dir` declares at `revision`; none when the revision has no such file or it
    /// declares no version of its own.
    async fn version_at(&self, revision: &Revision, dir: &RepoPath) -> Result<Option<CrateVersion>, GitError> {
        let operation = GitOperation::Show;
        let manifest = RepoPath::try_from(format!("{dir}/{MANIFEST}"))
            .map_err(|source| GitError::NotARepoPath { operation, source })?;
        if !self.tracks(revision, &manifest).await? {
            return Ok(None);
        }
        let object = format!("{revision}:{manifest}");
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("show"), arg("--end-of-options"), arg(&object)],
            )
            .await?;
        let manifest_text = utf8(operation, whole(operation, &captured.stdout, self.limits)?)?;
        Ok(package_version(&manifest_text))
    }

    /// The files whose mode differs between `base` and `head`, by their path at `head`: `--name-status` and `--numstat`
    /// do not show a mode, so a change of an executable bit with lines added would look like added lines only.
    async fn range_mode_changes(&self, base: &CommitId, head: &CommitId) -> Result<Vec<RepoPath>, GitError> {
        let operation = GitOperation::Diff;
        let (base, head) = (base.to_string(), head.to_string());
        let args = [
            arg("diff"),
            arg("--raw"),
            arg("-z"),
            arg("-M"),
            arg("--no-ext-diff"),
            arg("--no-textconv"),
            arg(&base),
            arg(&head),
            arg("--"),
        ];
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        parse_raw_modes(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// The files `commit` changed against `parent`, or without one against its first parent (none for a merge, all of
    /// its files for a commit with no parent).
    async fn commit_files(&self, commit: &CommitId, parent: Option<&CommitId>) -> Result<Vec<FileChange>, GitError> {
        let operation = GitOperation::DiffTree;
        let id = commit.to_string();
        let parent = parent.map(ToString::to_string);
        let mut args = vec![
            arg("diff-tree"),
            arg("-r"),
            arg("-z"),
            arg("--no-renames"),
            arg("--root"),
            arg("--no-commit-id"),
            arg("--no-ext-diff"),
            arg("--no-textconv"),
            arg("--raw"),
            arg("--numstat"),
        ];
        args.extend(parent.as_deref().map(arg));
        args.extend([arg(&id), arg("--")]);
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        parse_tree_diff(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// Two-parent resolution changes compared with the automatic merge, retaining first-parent changes for conflicts.
    async fn merge_resolution_files(&self, commit: &CommitFacts) -> Result<Option<Vec<FileChange>>, GitError> {
        let [first, second] = commit.parents.as_slice() else {
            return Ok(None);
        };
        let automatic = self.automatic_merge([first, second]).await?;
        let mut own = Vec::new();
        for file in commit.merge_files.first().into_iter().flatten() {
            if automatic.conflicts.contains(&file.path) {
                // Conflict markers cannot tell which lines the resolution authored; retain the first-parent judgment.
                own.push(file.clone());
            } else {
                own.extend(self.resolution_changes(commit, &automatic, file).await?);
            }
        }
        Ok(Some(own))
    }

    /// Reconstructs an automatic merge once; exit 1 reports conflicts rather than a failed git operation.
    async fn automatic_merge(&self, parents: [&CommitId; 2]) -> Result<AutomaticMerge, GitError> {
        let operation = GitOperation::MergeTree;
        let [first, second] = parents;
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("merge-tree"),
                    arg("--write-tree"),
                    arg("--name-only"),
                    arg("-z"),
                    arg(first.as_str()),
                    arg(second.as_str()),
                ],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 | 1 } => {}
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        let output = whole(operation, &captured.stdout, self.limits)?;
        let mut fields = output.split(|byte| *byte == 0);
        let tree = fields.next().ok_or_else(|| unexpected(operation, output))?;
        let tree = commit_id(operation, &utf8(operation, tree)?)?;
        let conflicts = fields
            .take_while(|field| !field.is_empty())
            .map(|field| repo_path(operation, field))
            .collect::<Result<HashSet<_>, _>>()?;
        Ok(AutomaticMerge { tree, conflicts })
    }

    /// Reads one clean path's differences from its automatic result under the normal per-command output limit.
    async fn resolution_changes(
        &self,
        commit: &CommitFacts,
        automatic: &AutomaticMerge,
        file: &FileChange,
    ) -> Result<Vec<FileChange>, GitError> {
        let operation = GitOperation::DiffTree;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("diff-tree"),
                    arg("-r"),
                    arg("-z"),
                    arg("--no-renames"),
                    arg("--no-ext-diff"),
                    arg("--no-textconv"),
                    arg("--raw"),
                    arg("--numstat"),
                    arg(automatic.tree.as_str()),
                    arg(commit.id.as_str()),
                    arg("--"),
                    arg(&literal(&file.path)),
                ],
            )
            .await?;
        let mut changes = parse_tree_diff(operation, whole(operation, &captured.stdout, self.limits)?)?;
        for changed in &mut changes {
            changed.change = file.change.clone();
        }
        Ok(changes)
    }

    /// The lines added to the file `path` between `base` and `head`; `from` is where the file was when it was renamed.
    async fn added_in(
        &self,
        base: &CommitId,
        head: &CommitId,
        path: &RepoPath,
        from: Option<&RepoPath>,
    ) -> Result<Vec<AddedLine>, GitError> {
        Ok(self.patch_in(base, head, path, from, 0).await?.added)
    }

    /// The lines added to the file `path` between `base` and `head` and the unchanged ones around them, `context` lines
    /// before and after each change; `from` is where the file was when it was renamed.
    async fn patch_in(
        &self,
        base: &CommitId,
        head: &CommitId,
        path: &RepoPath,
        from: Option<&RepoPath>,
        context: u32,
    ) -> Result<Patch, GitError> {
        let operation = GitOperation::Diff;
        let (base, head) = (base.to_string(), head.to_string());
        let mut specs = vec![literal(path)];
        specs.extend(from.map(literal));
        let unified = format!("-U{context}");
        let mut args = vec![
            arg("diff"),
            arg(&unified),
            arg("-M"),
            arg("--no-color"),
            arg("--no-ext-diff"),
            arg("--no-textconv"),
            arg(&base),
            arg(&head),
            arg("--"),
        ];
        args.extend(specs.iter().map(|spec| arg(spec)));
        let mut patching = self.clone();
        patching.limits.max_output_bytes = patching.limits.max_output_bytes.max(MAX_PATCH_BYTES);
        let captured = patching.run_ok(operation, Reach::Local, &args).await?;
        parse_patch(operation, path, whole(operation, &captured.stdout, patching.limits)?)
    }
}

/// Git's automatic two-parent result and the paths where it could not merge cleanly.
#[derive(Debug)]
struct AutomaticMerge {
    /// Object ID of the tree written by merge-tree, including conflict markers where needed.
    tree: CommitId,
    /// Paths requiring a resolution, read before merge-tree's informational messages.
    conflicts: HashSet<RepoPath>,
}

/// The pathspec that names exactly `path`: no wildcard of it is a pattern.
fn literal(path: &RepoPath) -> String {
    format!(":(literal){path}")
}

/// A path git printed, as a [`RepoPath`].
fn repo_path(operation: GitOperation, bytes: &[u8]) -> Result<RepoPath, GitError> {
    RepoPath::try_from(utf8(operation, bytes)?).map_err(|source| GitError::NotARepoPath { operation, source })
}

/// What git printed as text.
fn utf8(operation: GitOperation, bytes: &[u8]) -> Result<String, GitError> {
    String::from_utf8(bytes.to_vec()).map_err(|source| GitError::NotUtf8 { operation, source })
}

/// What git printed as a number.
fn number(operation: GitOperation, bytes: &[u8]) -> Result<u32, GitError> {
    let text = utf8(operation, bytes)?;
    text.parse().map_err(|source| GitError::NotANumber {
        operation,
        text,
        source,
    })
}

/// What git printed as a commit ID.
fn commit_id(operation: GitOperation, text: &str) -> Result<CommitId, GitError> {
    text.trim()
        .parse()
        .map_err(|source| GitError::NotACommit { operation, source })
}

/// The error for output that is not what git prints for the operation.
fn unexpected(operation: GitOperation, output: &[u8]) -> GitError {
    GitError::Unexpected {
        operation,
        output: String::from_utf8_lossy(output).chars().take(200).collect(),
    }
}

/// What a file entry of `git diff --name-status -z` says: how it changed and its path (where it is now).
type Named = (Change, RepoPath);

/// Reads the output of `git diff --name-status -z -M`: a status, then the path, or for a rename the old and the new.
pub(super) fn parse_name_status(operation: GitOperation, bytes: &[u8]) -> Result<Vec<Named>, GitError> {
    let mut tokens = bytes.split(|byte| *byte == 0).filter(|token| !token.is_empty());
    let mut named = Vec::new();
    while let Some(status) = tokens.next() {
        let first = tokens.next().ok_or_else(|| unexpected(operation, status))?;
        let entry = match status.split_first() {
            Some((b'A', [])) => (Change::Added, repo_path(operation, first)?),
            Some((b'M' | b'T', [])) => (Change::Modified, repo_path(operation, first)?),
            Some((b'D', [])) => (Change::Deleted, repo_path(operation, first)?),
            Some((b'R', score)) if score.iter().all(u8::is_ascii_digit) => {
                let second = tokens.next().ok_or_else(|| unexpected(operation, status))?;
                (
                    Change::Renamed {
                        from: repo_path(operation, first)?,
                    },
                    repo_path(operation, second)?,
                )
            }
            _ => return Err(unexpected(operation, status)),
        };
        named.push(entry);
    }
    Ok(named)
}

/// The lines of one entry of a `--numstat`: a number for each of added and removed, or `-` for a binary file.
fn parse_lines(operation: GitOperation, added: &[u8], removed: &[u8]) -> Result<Lines, GitError> {
    if added == b"-" && removed == b"-" {
        return Ok(Lines::Binary);
    }
    Ok(Lines::Text {
        added: number(operation, added)?,
        removed: number(operation, removed)?,
    })
}

/// Reads the output of `git diff --numstat -z -M`: `added TAB removed TAB path`, or for a rename an empty path and then
/// the old and the new. The lines of each file are keyed by the path it has now.
pub(super) fn parse_numstat(operation: GitOperation, bytes: &[u8]) -> Result<HashMap<RepoPath, Lines>, GitError> {
    let mut tokens = bytes.split(|byte| *byte == 0).filter(|token| !token.is_empty());
    let mut counted = HashMap::new();
    while let Some(entry) = tokens.next() {
        let mut parts = entry.splitn(3, |byte| *byte == b'\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(unexpected(operation, entry));
        };
        let lines = parse_lines(operation, added, removed)?;
        let path = if path.is_empty() {
            // A rename: the old path, then the new.
            tokens.next().ok_or_else(|| unexpected(operation, entry))?;
            tokens.next().ok_or_else(|| unexpected(operation, entry))?
        } else {
            path
        };
        counted.insert(repo_path(operation, path)?, lines);
    }
    Ok(counted)
}

/// Puts the lines of each file next to how it changed.
pub(super) fn join_changes(
    operation: GitOperation,
    named: Vec<Named>,
    mut counted: HashMap<RepoPath, Lines>,
) -> Result<Vec<FileChange>, GitError> {
    named
        .into_iter()
        .map(|(change, path)| match counted.remove(&path) {
            Some(lines) => Ok(FileChange { path, change, lines }),
            None => Err(unexpected(operation, path.as_str().as_bytes())),
        })
        .collect()
}

/// Reads the output of `git log` with the format `%H %x00 %P %x00 %s %x00 %b %x00`: four fields of each commit, each
/// ended by a NUL, and a line break after the commit. The files are not in it yet.
fn parse_log(operation: GitOperation, bytes: &[u8]) -> Result<Vec<CommitFacts>, GitError> {
    let mut fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    // What follows the last NUL is the line break git ends the last commit with.
    match fields.pop() {
        Some(rest) if rest.iter().all(u8::is_ascii_whitespace) => {}
        Some(rest) => return Err(unexpected(operation, rest)),
        None => return Ok(Vec::new()),
    }
    let mut commits = Vec::new();
    for record in fields.chunks(LOG_FIELDS) {
        let &[id, parents, subject, body] = record else {
            return Err(unexpected(operation, &record.concat()));
        };
        // A message that is not UTF-8 is read with its bad bytes replaced, as the added lines are: the checks look in
        // it only for ASCII prefixes and lines, which the replacement leaves as they are.
        commits.push(CommitFacts {
            id: commit_id(operation, &utf8(operation, id)?)?,
            parents: utf8(operation, parents)?
                .split_whitespace()
                .map(|parent| commit_id(operation, parent))
                .collect::<Result<_, _>>()?,
            subject: String::from_utf8_lossy(subject).trim().to_owned(),
            body: String::from_utf8_lossy(body).trim_end().to_owned(),
            files: Vec::new(),
            merge_files: Vec::new(),
            merge_own: None,
        });
    }
    Ok(commits)
}

/// A commit's ID, parents and subject line, as read from `git log --format=%H%x00%P%x00%s%x00`.
struct CommitSummary {
    /// The commit ID.
    id: CommitId,
    /// The commit's parents, in git's order (first parent first).
    parents: Vec<CommitId>,
    /// The commit's subject line.
    subject: String,
}

/// Reads the output of `git log --format=%H%x00%P%x00%s%x00`: ID, space-separated parents and subject, each ended by NUL.
fn parse_commit_summaries(operation: GitOperation, bytes: &[u8]) -> Result<Vec<CommitSummary>, GitError> {
    let mut fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    match fields.pop() {
        Some(rest) if rest.iter().all(u8::is_ascii_whitespace) => {}
        Some(rest) => return Err(unexpected(operation, rest)),
        None => return Ok(Vec::new()),
    }
    let mut commits = Vec::new();
    for record in fields.chunks(3) {
        let &[id, parents, subject] = record else {
            return Err(unexpected(operation, &record.concat()));
        };
        commits.push(CommitSummary {
            id: commit_id(operation, utf8(operation, id)?.trim())?,
            parents: utf8(operation, parents)?
                .split_whitespace()
                .map(|parent| commit_id(operation, parent))
                .collect::<Result<_, _>>()?,
            subject: String::from_utf8_lossy(subject).trim().to_owned(),
        });
    }
    Ok(commits)
}

/// Reads the output of `git rev-list`: one commit ID per line.
fn parse_rev_list(operation: GitOperation, bytes: &[u8]) -> Result<Vec<CommitId>, GitError> {
    let text = utf8(operation, bytes)?;
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| commit_id(operation, line.trim()))
        .collect()
}

/// Reads the output of `git log --format=%H%x00%B%x00`: the ID and the whole message of each commit, each ended by a NUL,
/// and a line break after the commit. A message that is not UTF-8 is read with its bad bytes replaced: the trailers that
/// are looked for in it are ASCII.
fn parse_messages(operation: GitOperation, bytes: &[u8]) -> Result<Vec<CommitMessage>, GitError> {
    let mut fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    match fields.pop() {
        Some(rest) if rest.iter().all(u8::is_ascii_whitespace) => {}
        Some(rest) => return Err(unexpected(operation, rest)),
        None => return Ok(Vec::new()),
    }
    let mut messages = Vec::new();
    for record in fields.chunks(2) {
        let &[id, message] = record else {
            return Err(unexpected(operation, &record.concat()));
        };
        messages.push(CommitMessage {
            id: commit_id(operation, utf8(operation, id)?.trim())?,
            message: String::from_utf8_lossy(message).trim_end().to_owned(),
        });
    }
    Ok(messages)
}

/// Reads the output of `git log --format=%H%x00%an%x00`: the ID and the author's name of each commit, each ended by a
/// NUL, and a line break after the commit. A name that is not UTF-8 is read with its bad bytes replaced: it is shown to
/// the human, who can still tell whose it is.
fn parse_authors(operation: GitOperation, bytes: &[u8]) -> Result<BTreeMap<CommitId, String>, GitError> {
    let mut fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    match fields.pop() {
        Some(rest) if rest.iter().all(u8::is_ascii_whitespace) => {}
        Some(rest) => return Err(unexpected(operation, rest)),
        None => return Ok(BTreeMap::new()),
    }
    let mut authors = BTreeMap::new();
    for record in fields.chunks(2) {
        let &[id, name] = record else {
            return Err(unexpected(operation, &record.concat()));
        };
        authors.insert(
            commit_id(operation, &utf8(operation, id)?)?,
            String::from_utf8_lossy(name).trim().to_owned(),
        );
    }
    Ok(authors)
}

/// Reads the output of `git diff-tree -r -z --no-renames --raw --numstat`: the raw entries (`:modes ids status`, then the
/// path), then the numstat entries.
fn parse_tree_diff(operation: GitOperation, bytes: &[u8]) -> Result<Vec<FileChange>, GitError> {
    let mut tokens = bytes
        .split(|byte| *byte == 0)
        .filter(|token| !token.is_empty())
        .peekable();
    let mut named = Vec::new();
    while let Some(raw) = tokens.next_if(|token| token.starts_with(b":")) {
        let status = raw
            .rsplit(|byte| *byte == b' ')
            .next()
            .ok_or_else(|| unexpected(operation, raw))?;
        let path = repo_path(operation, tokens.next().ok_or_else(|| unexpected(operation, raw))?)?;
        let change = match status {
            b"A" => Change::Added,
            b"M" | b"T" => Change::Modified,
            b"D" => Change::Deleted,
            _ => return Err(unexpected(operation, raw)),
        };
        named.push((change, path));
    }
    let rest: Vec<u8> = tokens
        .flat_map(|token| token.iter().copied().chain(std::iter::once(0)))
        .collect();
    join_changes(operation, named, parse_numstat(operation, &rest)?)
}

/// The mode git writes for the side of a change where the file is not: before an addition, after a deletion.
const NO_FILE_MODE: &[u8] = b"000000";

/// Reads the output of `git diff --raw -z -M` for the files whose mode changed: each entry is `:old new ids status`,
/// then its path, or for a rename or a copy the old path and the new. A file that was added or deleted has a mode on one
/// side only, and its mode did not change.
fn parse_raw_modes(operation: GitOperation, bytes: &[u8]) -> Result<Vec<RepoPath>, GitError> {
    let mut tokens = bytes.split(|byte| *byte == 0).filter(|token| !token.is_empty());
    let mut changed = Vec::new();
    while let Some(raw) = tokens.next() {
        let fields: Vec<&[u8]> = raw.split(|byte| *byte == b' ').collect();
        let &[old, new, _, _, status] = fields.as_slice() else {
            return Err(unexpected(operation, raw));
        };
        let old = old.strip_prefix(b":").ok_or_else(|| unexpected(operation, raw))?;
        let mut path = tokens.next().ok_or_else(|| unexpected(operation, raw))?;
        match status.first() {
            // A rename or a copy names the old path first: the file is now at the second.
            Some(b'R' | b'C') => path = tokens.next().ok_or_else(|| unexpected(operation, raw))?,
            Some(_) => {}
            None => return Err(unexpected(operation, raw)),
        }
        if old != new && old != NO_FILE_MODE && new != NO_FILE_MODE {
            changed.push(repo_path(operation, path)?);
        }
    }
    Ok(changed)
}

/// The lines of a file that a diff shows: those it adds and those it shows around them unchanged.
#[derive(Debug, Default)]
struct Patch {
    /// The lines added, in the order of their numbers.
    added: Vec<AddedLine>,
    /// The lines shown unchanged, in the order of their numbers.
    unchanged: Vec<UnchangedLine>,
}

/// Reads a diff: the lines that each hunk adds and the unchanged ones it shows, from the number its header gives.
fn parse_patch(operation: GitOperation, path: &RepoPath, bytes: &[u8]) -> Result<Patch, GitError> {
    let mut parsed = Patch::default();
    // Lines of the hunk that are still to be read on the old side and on the new, and the number of the next new line.
    let (mut old_left, mut new_left, mut number) = (0_u32, 0_u32, 0_u32);
    for line in bytes.split(|byte| *byte == b'\n') {
        if old_left == 0 && new_left == 0 {
            if let Some(header) = line.strip_prefix(b"@@ -") {
                (old_left, number, new_left) = parse_hunk_header(operation, header)?;
            }
            continue;
        }
        match line.split_first() {
            Some((b'-', _)) if old_left > 0 => old_left = old_left.saturating_sub(1),
            Some((b'+', text)) if new_left > 0 => {
                parsed.added.push(AddedLine {
                    path: path.clone(),
                    number,
                    text: line_text(text),
                });
                number = number.saturating_add(1);
                new_left = new_left.saturating_sub(1);
            }
            Some((b' ', text)) if old_left > 0 && new_left > 0 => {
                parsed.unchanged.push(UnchangedLine {
                    path: path.clone(),
                    number,
                    text: line_text(text),
                });
                number = number.saturating_add(1);
                old_left = old_left.saturating_sub(1);
                new_left = new_left.saturating_sub(1);
            }
            // The note that the last line of a file has no line break belongs to the line before it.
            Some((b'\\', _)) => {}
            _ => return Err(unexpected(operation, line)),
        }
    }
    Ok(parsed)
}

/// The text of a line of a diff, without its carriage return.
fn line_text(text: &[u8]) -> String {
    String::from_utf8_lossy(text.strip_suffix(b"\r").unwrap_or(text)).into_owned()
}

/// Reads what follows `@@ -` in a hunk header: `old[,count] +new[,count] @@`, as the lines the hunk has on the old side, the
/// number of its first new line and the lines it has on the new side — unchanged ones included.
fn parse_hunk_header(operation: GitOperation, header: &[u8]) -> Result<(u32, u32, u32), GitError> {
    let text = utf8(operation, header)?;
    let wrong = || unexpected(operation, header);
    let (ranges, _) = text.split_once(" @@").ok_or_else(wrong)?;
    let (old, new) = ranges.split_once(" +").ok_or_else(wrong)?;
    // A range with no count is one line.
    let range = |text: &str| -> Result<(u32, u32), GitError> {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Ok((
            number(operation, start.as_bytes())?,
            number(operation, count.as_bytes())?,
        ))
    };
    let (_, removed) = range(old)?;
    let (start, added) = range(new)?;
    Ok((removed, start, added))
}
