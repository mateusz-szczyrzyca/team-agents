//! Unit tests of the `/info` page: the order of its branches, the reading of git's list, and the minute during which a
//! remote answer is kept.

use std::time::{Duration, Instant};

use agent_core::state::Timestamp;

use super::{BranchListError, LocalBranch, Remote, RemoteCache, VERSIONS, order_branches, parse_branches};

/// The moment `seconds` after the epoch as a timestamp.
fn stamp(seconds: i64) -> Timestamp {
    Timestamp::from_utc(time::UtcDateTime::from_unix_timestamp(seconds).unwrap()).unwrap()
}

/// A branch whose last commit is at `seconds` after the epoch.
fn branch(name: &str, seconds: i64) -> LocalBranch {
    LocalBranch {
        name: name.to_owned(),
        committed: stamp(seconds),
        commit: String::from("abc1234"),
        subject: String::from("Change"),
    }
}

/// The names of `branches`, in their order.
fn names(branches: &[LocalBranch]) -> Vec<&str> {
    branches.iter().map(|branch| branch.name.as_str()).collect()
}

#[test]
fn the_branch_with_the_newest_commit_is_listed_first() {
    let mut branches = vec![branch("old", 100), branch("new", 300), branch("middle", 200)];

    order_branches(&mut branches);

    assert_eq!(names(&branches), vec!["new", "middle", "old"]);
}

#[test]
fn branches_with_the_same_commit_time_are_listed_by_name() {
    let mut branches = vec![branch("zeta", 100), branch("alpha", 100)];

    order_branches(&mut branches);

    assert_eq!(names(&branches), vec!["alpha", "zeta"]);
}

#[test]
fn parse_reads_the_name_time_commit_and_subject_of_each_line() {
    let text = "agents/x/1\t1700000500\tdeadbee\tFix the thing\nmain\t1700000000\tcafe123\tFirst commit\n";

    let branches = parse_branches(text).unwrap();

    assert_eq!(branches.len(), 2);
    assert_eq!(branches[0].name, "agents/x/1");
    assert_eq!(branches[0].committed, stamp(1_700_000_500));
    assert_eq!(branches[0].commit, "deadbee");
    assert_eq!(branches[0].subject, "Fix the thing");
    assert_eq!(branches[1].name, "main");
}

#[test]
fn parse_keeps_a_tab_that_the_subject_holds() {
    let branches = parse_branches("main\t1700000000\tcafe123\tcolumn\tvalue\n").unwrap();

    assert_eq!(branches[0].subject, "column\tvalue");
}

#[test]
fn parse_refuses_a_line_without_four_fields() {
    let error = parse_branches("main\t1700000000\tcafe123\n").unwrap_err();

    assert!(matches!(error, BranchListError::Fields { .. }), "{error:?}");
}

#[test]
fn parse_refuses_a_commit_time_that_is_not_a_number() {
    let error = parse_branches("main\tyesterday\tcafe123\tFirst commit\n").unwrap_err();

    assert!(matches!(error, BranchListError::Number { .. }), "{error:?}");
}

#[test]
fn a_remote_answer_is_kept_for_a_minute_and_not_after() {
    let cache = RemoteCache::default();
    let now = Instant::now();
    cache.store(
        String::from("octo/widgets"),
        now,
        Remote::Unavailable {
            reason: String::from("down"),
        },
    );

    assert!(matches!(
        cache.fresh("octo/widgets", now + Duration::from_secs(59)),
        Some(Remote::Unavailable { .. })
    ));
    assert!(cache.fresh("octo/widgets", now + Duration::from_secs(61)).is_none());
    assert!(cache.fresh("octo/other", now).is_none());
}

#[test]
fn the_versions_name_the_four_crates_of_the_build_in_order() {
    let names: Vec<&str> = VERSIONS.iter().map(|(name, _)| *name).collect();

    assert_eq!(names, ["agent-web", "agent-core", "agent-runtime", "agent"]);
}

#[test]
fn the_version_of_the_agent_crate_is_the_one_in_its_manifest() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../agent/Cargo.toml")).unwrap();
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap();

    let shown = VERSIONS
        .iter()
        .find(|(name, _)| *name == "agent")
        .map(|(_, version)| *version);

    assert_eq!(shown, Some(version));
}

use std::path::PathBuf;

use agent_core::local_time::Zone;

use super::{GitSize, LocalBranches, RepoView, WorktreeHead, WorktreeView, human_size, markup, order_worktrees};

/// A worktree view of `task` with `size`.
fn worktree(task: &str, size: GitSize) -> WorktreeView {
    on_branch(task, size, "main", None)
}

/// A worktree view of `task` with `size` on the branch `name`, with the GitHub comparison `compare` when origin has it.
fn on_branch(task: &str, size: GitSize, name: &str, compare: Option<&str>) -> WorktreeView {
    WorktreeView::new(
        String::from(task),
        size,
        WorktreeHead::OnBranch {
            name: String::from(name),
            compare: compare.map(String::from),
        },
    )
}

/// A repository `widgets` with `worktrees` and nothing else to show.
fn repo_with(worktrees: Vec<WorktreeView>) -> RepoView {
    RepoView {
        name: String::from("widgets"),
        path: PathBuf::from("/home/example/worktrees/widgets/task-1"),
        branches: LocalBranches::Listed(Vec::new()),
        remote: Remote::Unavailable {
            reason: String::from("no origin"),
        },
        git_size: GitSize::Bytes(10),
        worktrees,
    }
}

#[test]
fn a_size_is_shown_in_binary_units_with_one_decimal() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1536), "1.5 KiB");
    assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    assert_eq!(human_size(13_207_024_435), "12.3 GiB");
    assert_eq!(human_size(2 * 1024 * 1024 * 1024 * 1024), "2.0 TiB");
}

#[test]
fn the_largest_worktree_is_listed_first_and_unmeasured_ones_last() {
    let mut worktrees = vec![
        worktree("task-small", GitSize::Bytes(10)),
        worktree("task-new", GitSize::Measuring),
        worktree("task-big", GitSize::Bytes(900)),
        worktree("task-broken", GitSize::Failed("the tree cannot be read")),
        worktree("task-mid", GitSize::Bytes(500)),
    ];

    order_worktrees(&mut worktrees);

    let tasks: Vec<&str> = worktrees.iter().map(|view| view.task.as_str()).collect();
    assert_eq!(tasks, ["task-big", "task-mid", "task-small", "task-broken", "task-new"]);
}

#[test]
fn a_repository_shows_its_worktrees_their_count_and_their_total_size() {
    let repo = repo_with(vec![
        worktree("task-big", GitSize::Bytes(3 * 1024 * 1024 * 1024)),
        worktree("task-small", GitSize::Bytes(1024 * 1024 * 1024)),
    ]);

    let page = markup(&[repo], Zone::Utc, None).to_string();

    assert!(page.contains("data-worktrees-count=\"2\""), "{page}");
    assert!(page.contains("data-worktrees-bytes=\"4294967296\""), "{page}");
    assert!(page.contains("2 worktrees, 4.0 GiB"), "{page}");
    assert!(
        page.contains("data-worktree=\"task-big\" data-worktree-size=\"3221225472\""),
        "{page}"
    );
    assert!(page.contains("task-big — 3.0 GiB"), "{page}");
    assert!(page.contains("href=\"/worktrees\""), "{page}");
}

#[test]
fn a_worktree_not_measured_yet_is_named_and_left_out_of_the_total() {
    let repo = repo_with(vec![
        worktree("task-done", GitSize::Bytes(2048)),
        worktree("task-new", GitSize::Measuring),
    ]);

    let page = markup(&[repo], Zone::Utc, None).to_string();

    assert!(page.contains("data-worktrees-bytes=\"2048\""), "{page}");
    assert!(page.contains("1 being measured"), "{page}");
    assert!(
        page.contains("data-worktree=\"task-new\" data-worktree-size=\"measuring\""),
        "{page}"
    );
}

#[test]
fn a_repository_without_worktrees_says_so() {
    let page = markup(&[repo_with(Vec::new())], Zone::Utc, None).to_string();

    assert!(page.contains("data-worktrees-count=\"0\""), "{page}");
    assert!(page.contains("no worktree"), "{page}");
}

#[test]
fn a_worktree_on_a_branch_shows_its_size_then_its_branch_and_links() {
    let pushed = on_branch(
        "task-pushed",
        GitSize::Bytes(1024),
        "agents/pushed",
        Some("https://github.com/octo/widgets/compare/main...agents/pushed"),
    );
    let local = on_branch("task-local", GitSize::Bytes(2048), "agents/local", None);
    let detached = WorktreeView::new(
        String::from("task-detached"),
        GitSize::Bytes(4096),
        WorktreeHead::Detached,
    );
    let page = markup(&[repo_with(vec![pushed, local, detached])], Zone::Utc, None).to_string();
    assert!(page.contains("task-pushed — 1.0 KiB — agents/pushed"), "{page}");
    assert!(page.contains("href=\"/diff/task-pushed\""), "{page}");
    assert!(
        page.contains("href=\"https://github.com/octo/widgets/compare/main...agents/pushed\">GitHub</a>"),
        "{page}"
    );
    assert!(page.contains("href=\"/diff/task-local\""), "{page}");
    assert!(!page.contains("compare/main...agents/local"), "{page}");
    assert!(page.contains("task-detached — 4.0 KiB"), "{page}");
    assert!(!page.contains("/diff/task-detached"), "{page}");
}
