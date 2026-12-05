//! A merge in progress in the checkout a commit is judged in: the run of a team that publishes every item from its own
//! branch refuses the merge when it brings in a commit that is no part of `origin/<base>` as last fetched, and a merge
//! of the base — and every merge of a team that publishes through an integration branch — is not judged, as before.

#[cfg(test)]
mod guard_merges {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, Checks, PublicationMode};
    use agent_core::ids::BranchName;
    use agent_core::repo_path::{PathPattern, PathPatterns};
    use agent_core::state::CommitId;
    use agent_runtime::commit_guard::foreign_merge;
    use agent_runtime::commit_guard::{CommitKind, GuardError, Judged, Operation, judge_staged};
    use agent_runtime::git::{CommitIdentity, Git};

    /// Runs real git for the setup of a test and returns its output without the last line break.
    fn raw(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_owned()
    }

    fn handle(dir: &Path) -> Git {
        Git::new(
            AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
            CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
        )
    }

    fn write(repo: &Path, name: &str, text: &str) {
        let path = repo.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn commit(repo: &Path, subject: &str) -> CommitId {
        raw(repo, &["add", "-A"]);
        raw(repo, &["commit", "-q", "-m", subject]);
        raw(repo, &["rev-parse", "HEAD"]).parse().unwrap()
    }

    fn rules() -> Checks {
        Checks {
            test_paths: PathPatterns::try_from(vec!["tests/".parse::<PathPattern>().unwrap()]).unwrap(),
            ..Checks::default()
        }
    }

    fn base() -> BranchName {
        "main".parse().unwrap()
    }

    /// A repository in which `feature` split from `main`, the base moved on after it (`origin/main` follows it), and a
    /// branch `other` holds a commit that is no part of `origin/main`: each item's work is one such branch.
    struct Fixture {
        /// Keeps the directory.
        _tmp: tempfile::TempDir,
        /// The repository.
        repo: PathBuf,
        /// The commit only `other` has: no part of `origin/main`.
        foreign: CommitId,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        raw(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, "README.md", "readme\n");
        commit(&repo, "Start");
        raw(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        raw(&repo, &["switch", "-q", "-c", "feature"]);
        write(&repo, "feature.md", "feature\n");
        commit(&repo, "Feature work");
        raw(&repo, &["switch", "-q", "-c", "base", "main"]);
        write(&repo, "base.md", "base\n");
        let moved = commit(&repo, "Base moves on");
        raw(&repo, &["update-ref", "refs/remotes/origin/main", moved.as_str()]);
        raw(&repo, &["switch", "-q", "-c", "other", "main"]);
        write(&repo, "other.md", "other\n");
        let foreign = commit(&repo, "Other work");
        raw(&repo, &["switch", "-q", "feature"]);
        Fixture {
            _tmp: tmp,
            repo,
            foreign,
        }
    }

    /// Starts a merge of `source` in `repo` the way an agent does: through git, without committing it, so the checkout
    /// has the merge in progress that the hook of the merge commit judges.
    fn merging(repo: &Path, source: &str) {
        raw(repo, &["merge", "-q", "--no-commit", "--no-ff", source]);
    }

    /// What the guard says about the commit of the merge in progress in `fixture`, judging it for a team that
    /// publishes `publication`.
    async fn judged(fixture: &Fixture, publication: PublicationMode) -> Result<Judged, GuardError> {
        judge_staged(
            &handle(&fixture.repo),
            &rules(),
            &base(),
            "Merge branch 'other'",
            CommitKind::New,
            publication,
        )
        .await
    }

    /// The merge git keeps in the checkout: `MERGE_HEAD` of the repository.
    fn merge_in_progress(repo: &Path) -> std::path::PathBuf {
        repo.join(".git").join("MERGE_HEAD")
    }

    // Rule: a run that publishes every item from its own branch may merge `origin/<base>`: that merge brings in the
    // history of the base, no work of another item.
    #[tokio::test]
    async fn a_merge_of_the_base_in_a_per_item_run_is_not_judged() {
        let fixture = fixture();
        merging(&fixture.repo, "origin/main");

        let got = judged(&fixture, PublicationMode::PerItem).await.unwrap();

        assert_eq!(got, Judged::NotAuthored(Operation::Merge));
    }

    // Rule: the same run must not merge a branch whose commits are no part of `origin/<base>`: the refusal names the
    // commit the merge would bring in, and the check changes nothing — the merge stays in progress.
    #[tokio::test]
    async fn a_merge_of_another_branch_in_a_per_item_run_is_refused_with_the_merged_commit() {
        let fixture = fixture();
        merging(&fixture.repo, "other");

        let got = judged(&fixture, PublicationMode::PerItem).await.unwrap();

        assert_eq!(
            got,
            Judged::ForeignMerge {
                merged: fixture.foreign.clone()
            }
        );
        assert!(
            merge_in_progress(&fixture.repo).exists(),
            "the judge of a staging area must not finish or abort the merge"
        );
    }

    // Rule: a team that publishes through an integration branch keeps the judging of today: its runs are told no mode,
    // and no merge of them is judged.
    #[tokio::test]
    async fn a_merge_in_an_integration_run_is_not_judged() {
        let fixture = fixture();
        merging(&fixture.repo, "other");

        let got = judged(&fixture, PublicationMode::Integration).await.unwrap();

        assert_eq!(got, Judged::NotAuthored(Operation::Merge));
    }

    /// Replaces what `MERGE_HEAD` of the merge in progress in `fixture` names with `lines`: an octopus merge names one
    /// commit a line.
    fn merge_heads(fixture: &Fixture, lines: &[&str]) {
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(merge_in_progress(&fixture.repo), text).unwrap();
    }

    // Rule: every commit a merge brings in is judged, not only the first: a later line that names another item's work
    // is the one the refusal names.
    #[tokio::test]
    async fn a_later_merge_head_that_is_no_part_of_the_base_is_refused() {
        let fixture = fixture();
        merging(&fixture.repo, "origin/main");
        let base_tip = raw(&fixture.repo, &["rev-parse", "origin/main"]);
        merge_heads(&fixture, &[&base_tip, fixture.foreign.as_str()]);

        let got = judged(&fixture, PublicationMode::PerItem).await.unwrap();

        assert_eq!(
            got,
            Judged::ForeignMerge {
                merged: fixture.foreign.clone()
            }
        );
    }

    // Rule: a merge whose every head is part of the base brings in no other item's work.
    #[tokio::test]
    async fn merge_heads_that_are_all_part_of_the_base_are_not_judged() {
        let fixture = fixture();
        merging(&fixture.repo, "origin/main");
        let base_tip = raw(&fixture.repo, &["rev-parse", "origin/main"]);
        let start = raw(&fixture.repo, &["rev-parse", "main"]);
        merge_heads(&fixture, &[&base_tip, &start]);

        let got = judged(&fixture, PublicationMode::PerItem).await.unwrap();

        assert_eq!(got, Judged::NotAuthored(Operation::Merge));
    }

    // Rule: a `MERGE_HEAD` that cannot be read fails the judging with the file that could not be read, so the commit is
    // let through as not judged, never refused or allowed on a guess.
    #[tokio::test]
    async fn a_merge_head_that_cannot_be_read_names_the_file() {
        let fixture = fixture();
        merging(&fixture.repo, "origin/main");
        let file = merge_in_progress(&fixture.repo);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();

        let got = judged(&fixture, PublicationMode::PerItem).await;

        let Err(GuardError::MergeCommits { path, .. }) = got else {
            panic!("expected MergeCommits, got {got:?}");
        };
        assert_eq!(fixture.repo.join(&path).canonicalize().unwrap(), file);
    }

    // Rule: a line of `MERGE_HEAD` that is no commit ID fails the judging with that line.
    #[tokio::test]
    async fn a_merge_head_line_that_is_no_commit_id_is_named() {
        let fixture = fixture();
        merging(&fixture.repo, "origin/main");
        merge_heads(&fixture, &["not-a-commit-ü"]);

        let got = judged(&fixture, PublicationMode::PerItem).await;

        let Err(GuardError::MergeCommitValue { value, .. }) = got else {
            panic!("expected MergeCommitValue, got {got:?}");
        };
        assert_eq!(value, "not-a-commit-ü");
    }

    // Rule: the merge check alone — what a repository without a checks table is judged by — names the foreign commit
    // in a per-item run, and nothing in an integration run or without a merge in progress.
    #[tokio::test]
    async fn the_merge_check_alone_judges_only_a_per_item_merge_in_progress() {
        let fixture = fixture();
        let git = handle(&fixture.repo);

        let before = foreign_merge(&git, &base(), PublicationMode::PerItem).await.unwrap();
        merging(&fixture.repo, "other");
        let per_item = foreign_merge(&git, &base(), PublicationMode::PerItem).await.unwrap();
        let integration = foreign_merge(&git, &base(), PublicationMode::Integration)
            .await
            .unwrap();

        assert_eq!(
            (before, per_item, integration),
            (None, Some(fixture.foreign.clone()), None)
        );
    }
}
