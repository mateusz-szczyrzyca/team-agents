//! The numbered snapshot references of a round: the newest of a task stay, a merged round loses all of them, and a
//! reference that cannot be removed is reported while the others go. Read from real repositories in temporary directories.

#[cfg(test)]
mod snapshot_prune {
    use std::collections::BTreeSet;
    use std::num::NonZeroU32;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::ids::{RoundId, TaskId};
    use agent_core::snapshot_prune::HeldSnapshot;
    use agent_core::state::Timestamp;
    use agent_runtime::snapshot::{
        NumberedPruneError, PruneRule, PrunedSnapshots, prune_numbered_snapshots, take_checkpoint_snapshot,
        take_snapshot,
    };

    const ROUND: &str = "round-20261120-100000-r1r1";
    const OTHER_ROUND: &str = "round-20261120-110000-r2r2";
    const TASK: &str = "task-20261120-100000-t1t1";
    const OTHER_TASK: &str = "task-20261120-100000-t2t2";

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
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("text").trim_end().to_owned()
    }

    fn repository() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let repo = tmp.path().canonicalize().expect("a canonical path").join("repo");
        std::fs::create_dir(&repo).expect("the directory");
        raw(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), b"base\n").expect("a file");
        raw(&repo, &["add", "-A"]);
        raw(&repo, &["commit", "-q", "-m", "base"]);
        (tmp, repo)
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().expect("a UTF-8 path")).expect("an absolute path")
    }

    fn round(text: &str) -> RoundId {
        RoundId::from_str(text).expect("a round ID")
    }

    fn task(text: &str) -> TaskId {
        TaskId::from_str(text).expect("a task ID")
    }

    fn keep(count: u32) -> NonZeroU32 {
        NonZeroU32::new(count).expect("a bound")
    }

    fn at() -> Timestamp {
        Timestamp::from_utc(time::UtcDateTime::from_unix_timestamp(1_700_000_000).expect("a time"))
            .expect("a timestamp")
    }

    /// Takes `count` snapshots of `task_text` in `round_text`, each of a worktree that differs from the one before.
    async fn take(repo: &Path, round_text: &str, task_text: &str, count: u32) {
        for number in 1..=count {
            std::fs::write(repo.join("work.bin"), format!("{task_text} {number}\n")).expect("an uncommitted file");
            take_snapshot(&abs(repo), &round(round_text), &task(task_text), at(), u64::MAX)
                .await
                .expect("a snapshot");
        }
    }

    /// The snapshot references git holds, sorted.
    fn references(repo: &Path) -> Vec<String> {
        raw(repo, &["for-each-ref", "--format=%(refname)", "refs/agents/snapshots/"])
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn reference(round_text: &str, task_text: &str, leaf: &str) -> String {
        format!("refs/agents/snapshots/{round_text}/{task_text}/{leaf}")
    }

    fn held(task_text: &str, number: u32) -> HeldSnapshot {
        HeldSnapshot {
            task: task(task_text),
            number,
        }
    }

    fn pruned(round_text: &str, task_text: &str, numbers: &[u32]) -> PrunedSnapshots {
        PrunedSnapshots {
            round: round(round_text),
            task: task(task_text),
            numbers: numbers.to_vec(),
        }
    }

    #[tokio::test]
    async fn five_snapshots_leave_the_newest_three_references_with_their_trees_readable() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 5).await;
        let (round, task) = (round(ROUND), task(TASK));

        let report = prune_numbered_snapshots(
            &abs(&repo),
            PruneRule::Task {
                round: &round,
                task: &task,
                keep: keep(3),
                in_use: &[],
            },
        )
        .await;

        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[1, 2])]);
        assert_eq!(
            references(&repo),
            vec![
                reference(ROUND, TASK, "3"),
                reference(ROUND, TASK, "4"),
                reference(ROUND, TASK, "5")
            ]
        );
        for number in 3..=5 {
            let listing = raw(
                &repo,
                &[
                    "ls-tree",
                    "-r",
                    &format!("{}^{{tree}}", reference(ROUND, TASK, &number.to_string())),
                ],
            );
            assert!(listing.contains("work.bin"), "snapshot {number} is readable: {listing}");
        }
    }

    #[tokio::test]
    async fn a_task_with_no_more_than_the_bound_loses_nothing() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 3).await;
        let (round, task) = (round(ROUND), task(TASK));

        let report = prune_numbered_snapshots(
            &abs(&repo),
            PruneRule::Task {
                round: &round,
                task: &task,
                keep: keep(3),
                in_use: &[],
            },
        )
        .await;

        assert!(report.failure.is_none() && report.removed.is_empty(), "{report:?}");
        assert_eq!(references(&repo).len(), 3);
    }

    #[tokio::test]
    async fn the_snapshots_of_another_task_and_of_another_round_are_not_touched() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 4).await;
        take(&repo, ROUND, OTHER_TASK, 4).await;
        take(&repo, OTHER_ROUND, TASK, 1).await;
        let (round, task) = (round(ROUND), task(TASK));

        let report = prune_numbered_snapshots(
            &abs(&repo),
            PruneRule::Task {
                round: &round,
                task: &task,
                keep: keep(1),
                in_use: &[],
            },
        )
        .await;

        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[1, 2, 3])]);
        let left = references(&repo);
        assert_eq!(left.iter().filter(|name| name.contains(OTHER_TASK)).count(), 4);
        assert_eq!(left.iter().filter(|name| name.contains(OTHER_ROUND)).count(), 1);
        assert_eq!(
            left.iter()
                .filter(|name| name.contains(ROUND) && name.contains(TASK))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn a_snapshot_a_briefing_was_built_from_stays_although_it_is_old() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 4).await;
        let (round, task) = (round(ROUND), task(TASK));
        let in_use = [held(TASK, 1)];

        let report = prune_numbered_snapshots(
            &abs(&repo),
            PruneRule::Task {
                round: &round,
                task: &task,
                keep: keep(2),
                in_use: &in_use,
            },
        )
        .await;

        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[2])]);
        assert!(references(&repo).contains(&reference(ROUND, TASK, "1")));
    }

    #[tokio::test]
    async fn a_merged_round_has_no_numbered_snapshot_left_and_another_round_keeps_its_own() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 2).await;
        take(&repo, ROUND, OTHER_TASK, 1).await;
        take(&repo, OTHER_ROUND, TASK, 2).await;
        let merged = BTreeSet::from([round(ROUND)]);

        let report = prune_numbered_snapshots(&abs(&repo), PruneRule::Rounds(&merged)).await;

        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(
            report.removed,
            vec![pruned(ROUND, TASK, &[1, 2]), pruned(ROUND, OTHER_TASK, &[1])]
        );
        assert_eq!(
            references(&repo),
            vec![reference(OTHER_ROUND, TASK, "3"), reference(OTHER_ROUND, TASK, "4")]
        );
    }

    #[tokio::test]
    async fn a_round_with_no_snapshot_is_nothing_to_do() {
        let (_tmp, repo) = repository();
        let merged = BTreeSet::from([round(ROUND)]);

        let report = prune_numbered_snapshots(&abs(&repo), PruneRule::Rounds(&merged)).await;

        assert!(report.failure.is_none() && report.removed.is_empty(), "{report:?}");
    }

    #[tokio::test]
    async fn references_that_are_not_numbered_snapshots_are_left_alone() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 1).await;
        let checkpoint = take_checkpoint_snapshot(&abs(&repo), &round(ROUND), &task(TASK), None)
            .await
            .expect("a checkpoint snapshot");
        let head = raw(&repo, &["rev-parse", "HEAD"]);
        for name in [
            "refs/agents/snapshots/loose",
            &reference(ROUND, TASK, "later"),
            &reference(ROUND, "not-a-task", "1"),
            &format!("{}/deeper", reference(ROUND, TASK, "9")),
        ] {
            raw(&repo, &["update-ref", name, &head]);
        }
        let merged = BTreeSet::from([round(ROUND)]);

        let report = prune_numbered_snapshots(&abs(&repo), PruneRule::Rounds(&merged)).await;

        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[1])]);
        assert_eq!(
            references(&repo).len(),
            5,
            "the checkpoint {} and four foreign ones",
            checkpoint.reference
        );
    }

    #[tokio::test]
    async fn a_reference_that_cannot_be_removed_is_reported_the_rest_goes_and_the_next_prune_removes_it() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 4).await;
        let (round, task) = (round(ROUND), task(TASK));
        let stuck = reference(ROUND, TASK, "2");
        let lock = repo.join(".git").join(format!("{stuck}.lock"));
        std::fs::write(&lock, b"").expect("a lock file git cannot pass");
        let rule = PruneRule::Task {
            round: &round,
            task: &task,
            keep: keep(1),
            in_use: &[],
        };

        let first = prune_numbered_snapshots(&abs(&repo), rule).await;

        assert!(
            matches!(&first.failure, Some(NumberedPruneError::Remove { reference, .. }) if *reference == stuck),
            "{first:?}"
        );
        assert_eq!(first.removed, vec![pruned(ROUND, TASK, &[1, 3])]);
        assert_eq!(references(&repo), vec![stuck.clone(), reference(ROUND, TASK, "4")]);

        std::fs::remove_file(&lock).expect("the lock goes");
        let second = prune_numbered_snapshots(&abs(&repo), rule).await;

        assert!(second.failure.is_none(), "{:?}", second.failure);
        assert_eq!(second.removed, vec![pruned(ROUND, TASK, &[2])]);
        assert_eq!(references(&repo), vec![reference(ROUND, TASK, "4")]);
    }
    #[tokio::test]
    async fn references_that_only_look_like_numbered_snapshots_are_never_pruned() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 4).await;
        let (round, task) = (round(ROUND), task(TASK));
        // Spellings that are not the reference a numbered snapshot is kept under: a prune must leave them alone.
        let foreign = ["01", "+3", "0"];
        for leaf in foreign {
            raw(&repo, &["update-ref", &reference(ROUND, TASK, leaf), "HEAD"]);
        }
        let rule = PruneRule::Task {
            round: &round,
            task: &task,
            keep: keep(1),
            in_use: &[],
        };

        let report = prune_numbered_snapshots(&abs(&repo), rule).await;

        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[1, 2, 3])]);
        let mut expected: Vec<String> = foreign.iter().map(|leaf| reference(ROUND, TASK, leaf)).collect();
        expected.push(reference(ROUND, TASK, "4"));
        expected.sort();
        assert_eq!(references(&repo), expected);
    }

    #[tokio::test]
    async fn a_non_canonical_number_does_not_count_as_a_newer_snapshot() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 4).await;
        let (round, task) = (round(ROUND), task(TASK));
        // `+5` and `01` are not the references a numbered snapshot is kept under. If they counted, `+5` would take the
        // place of snapshot 4 among the newest two, and `01` would be taken for snapshot 1.
        for leaf in ["+5", "01"] {
            raw(&repo, &["update-ref", &reference(ROUND, TASK, leaf), "HEAD"]);
        }
        let rule = PruneRule::Task {
            round: &round,
            task: &task,
            keep: keep(2),
            in_use: &[],
        };

        let report = prune_numbered_snapshots(&abs(&repo), rule).await;

        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[1, 2])]);
        let mut expected: Vec<String> = ["3", "4", "+5", "01"]
            .iter()
            .map(|leaf| reference(ROUND, TASK, leaf))
            .collect();
        expected.sort();
        assert_eq!(references(&repo), expected);
    }

    #[tokio::test]
    async fn a_listing_that_fails_removes_nothing_and_says_so() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let broken = tmp.path().canonicalize().expect("a canonical path").join("broken");
        std::fs::create_dir(&broken).expect("the directory");
        // A worktree whose git directory is gone: git cannot list any reference from it.
        std::fs::write(
            broken.join(".git"),
            format!("gitdir: {}\n", broken.join("missing").display()),
        )
        .expect("a broken git file");
        let rounds: BTreeSet<RoundId> = [round(ROUND)].into_iter().collect();

        let report = prune_numbered_snapshots(&abs(&broken), PruneRule::Rounds(&rounds)).await;

        assert!(
            matches!(report.failure, Some(NumberedPruneError::List { .. })),
            "{report:?}"
        );
        assert_eq!(report.removed, Vec::new());
    }
    #[tokio::test]
    async fn an_open_round_keeps_the_newest_of_each_task_and_no_other_round_is_touched() {
        let (_tmp, repo) = repository();
        take(&repo, ROUND, TASK, 4).await;
        take(&repo, OTHER_ROUND, TASK, 4).await;
        let open: BTreeSet<RoundId> = [round(ROUND)].into_iter().collect();

        let report = prune_numbered_snapshots(
            &abs(&repo),
            PruneRule::Open {
                rounds: &open,
                keep: keep(2),
            },
        )
        .await;

        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(report.removed, vec![pruned(ROUND, TASK, &[1, 2])]);
        // Numbers count per task across rounds: the second round continues at five.
        let mut expected = vec![reference(ROUND, TASK, "3"), reference(ROUND, TASK, "4")];
        expected.extend((5..=8).map(|number| reference(OTHER_ROUND, TASK, &number.to_string())));
        expected.sort();
        assert_eq!(references(&repo), expected);
    }
}
