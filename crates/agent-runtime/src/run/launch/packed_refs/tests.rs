use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

use super::{PackedRefsOutcome, prepare_packed_refs};

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test Agent")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test Agent")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(args)
        .output()
        .expect("spawn git")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 git stdout")
}

fn init_repo_with_commit(dir: &Path) {
    git_ok(dir, &["init", "-q", "-b", "main"]);
    git_ok(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
}

#[test]
fn prepare_packed_refs_is_a_noop_when_already_relocated() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());
    git_ok(dir.path(), &["pack-refs", "--all"]);

    let common = dir.path().join(".git");
    let packed_dir = common.join("packed-refs.d");
    fs::create_dir(&packed_dir).expect("create packed-refs.d");
    let target_file = packed_dir.join("packed-refs");
    let original = fs::read(common.join("packed-refs")).expect("read packed-refs");
    fs::write(&target_file, &original).expect("write target");
    fs::remove_file(common.join("packed-refs")).expect("remove original");
    symlink("packed-refs.d/packed-refs", common.join("packed-refs")).expect("symlink");

    let refs_before = git_ok(dir.path(), &["for-each-ref"]);
    let outcome = prepare_packed_refs(&common);

    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");
    assert_eq!(
        fs::read_link(common.join("packed-refs")).expect("read_link"),
        Path::new("packed-refs.d/packed-refs")
    );
    assert_eq!(fs::read(&target_file).expect("read target"), original);
    assert_eq!(git_ok(dir.path(), &["for-each-ref"]), refs_before);
}

#[test]
fn prepare_packed_refs_creates_dir_and_symlink_when_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());

    let common = dir.path().join(".git");
    assert!(!common.join("packed-refs").exists());
    let refs_before = git_ok(dir.path(), &["for-each-ref"]);

    let outcome = prepare_packed_refs(&common);

    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");
    assert!(common.join("packed-refs.d").is_dir());
    assert_eq!(
        fs::read_link(common.join("packed-refs")).expect("read_link"),
        Path::new("packed-refs.d/packed-refs")
    );
    assert_eq!(git_ok(dir.path(), &["for-each-ref"]), refs_before);
}

#[test]
fn prepare_packed_refs_relocates_regular_file_and_preserves_refs() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());
    git_ok(dir.path(), &["branch", "topic"]);
    git_ok(dir.path(), &["tag", "v1"]);
    git_ok(dir.path(), &["pack-refs", "--all"]);

    let common = dir.path().join(".git");
    let original = fs::read(common.join("packed-refs")).expect("read packed-refs");
    assert_ne!(original, b"");
    let refs_before = git_ok(dir.path(), &["for-each-ref"]);

    let outcome = prepare_packed_refs(&common);

    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");
    assert_eq!(
        fs::read_link(common.join("packed-refs")).expect("read_link"),
        Path::new("packed-refs.d/packed-refs")
    );
    assert_eq!(
        fs::read(common.join("packed-refs.d").join("packed-refs")).expect("read relocated"),
        original
    );
    assert!(
        !common.join("packed-refs.lock").exists(),
        "lock must be removed after relocation"
    );
    assert_eq!(git_ok(dir.path(), &["for-each-ref"]), refs_before);
}

#[test]
fn prepare_packed_refs_reports_busy_and_leaves_file_unchanged_when_lock_is_held() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());
    git_ok(dir.path(), &["pack-refs", "--all"]);

    let common = dir.path().join(".git");
    let original = fs::read(common.join("packed-refs")).expect("read packed-refs");
    let lock = common.join("packed-refs.lock");
    fs::write(&lock, b"held").expect("create lock");

    let outcome = prepare_packed_refs(&common);

    assert!(matches!(outcome, PackedRefsOutcome::Busy), "got {outcome:?}");
    let meta = fs::symlink_metadata(common.join("packed-refs")).expect("metadata");
    assert!(meta.file_type().is_file(), "packed-refs must remain a regular file");
    assert_eq!(fs::read(common.join("packed-refs")).expect("read"), original);
    assert!(
        lock.exists(),
        "existing lock owned by another process must not be removed"
    );
}

#[test]
fn prepare_packed_refs_reports_unexpected_for_foreign_symlink_or_directory() {
    let dir_sym = tempfile::tempdir().expect("tempdir sym");
    init_repo_with_commit(dir_sym.path());
    let common_sym = dir_sym.path().join(".git");
    symlink("elsewhere/packed-refs", common_sym.join("packed-refs")).expect("foreign symlink");

    let outcome_sym = prepare_packed_refs(&common_sym);
    assert!(
        matches!(outcome_sym, PackedRefsOutcome::Unexpected),
        "got {outcome_sym:?}"
    );
    assert_eq!(
        fs::read_link(common_sym.join("packed-refs")).expect("read_link"),
        Path::new("elsewhere/packed-refs")
    );

    let dir_sub = tempfile::tempdir().expect("tempdir dir");
    init_repo_with_commit(dir_sub.path());
    let common_dir = dir_sub.path().join(".git");
    fs::create_dir(common_dir.join("packed-refs")).expect("packed-refs dir");

    let outcome_dir = prepare_packed_refs(&common_dir);
    assert!(
        matches!(outcome_dir, PackedRefsOutcome::Unexpected),
        "got {outcome_dir:?}"
    );
    assert!(
        fs::symlink_metadata(common_dir.join("packed-refs"))
            .expect("meta")
            .file_type()
            .is_dir()
    );
}

#[test]
fn linked_worktree_commit_and_branch_delete_are_silent_with_readonly_common_top_level() {
    let dir = tempfile::tempdir().expect("tempdir");
    let main_repo = dir.path().join("main");
    let wt = dir.path().join("wt");
    fs::create_dir(&main_repo).expect("main dir");
    init_repo_with_commit(&main_repo);
    git_ok(&main_repo, &["branch", "to-delete"]);
    git_ok(&main_repo, &["pack-refs", "--all"]);
    git_ok(&main_repo, &["worktree", "add", "-q", "../wt", "-b", "feat"]);

    let common = main_repo.join(".git");
    let outcome = prepare_packed_refs(&common);
    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");

    fs::set_permissions(&common, fs::Permissions::from_mode(0o555)).expect("chmod a-w");

    let commit_out = Command::new("git")
        .current_dir(&wt)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_AUTHOR_NAME", "Test Agent")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test Agent")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(["commit", "--allow-empty", "-m", "x"])
        .output()
        .expect("git commit");

    let delete_out = Command::new("git")
        .current_dir(&wt)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .args(["branch", "-D", "to-delete"])
        .output()
        .expect("git branch -D");

    fs::set_permissions(&common, fs::Permissions::from_mode(0o755)).expect("restore permissions");

    let commit_err = String::from_utf8_lossy(&commit_out.stderr);
    assert!(commit_out.status.success(), "commit failed: {commit_err}");
    assert!(
        !commit_err.contains("packed-refs.lock"),
        "commit printed packed-refs.lock error: {commit_err}"
    );

    let delete_err = String::from_utf8_lossy(&delete_out.stderr);
    assert!(delete_out.status.success(), "branch -D failed: {delete_err}");
    assert!(
        !delete_err.contains("packed-refs.lock"),
        "branch -D printed packed-refs.lock error: {delete_err}"
    );
}

#[test]
fn relocate_regular_file_rechecks_under_lock_and_does_not_overwrite_relocated_target() {
    use std::os::unix::fs::MetadataExt as _;

    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());
    git_ok(dir.path(), &["tag", "v1"]);
    git_ok(dir.path(), &["pack-refs", "--all"]);

    let common = dir.path().join(".git");
    let packed_refs = common.join("packed-refs");
    assert!(matches!(prepare_packed_refs(&common), PackedRefsOutcome::Ready));

    let target = common.join("packed-refs.d/packed-refs");
    let ino_before = fs::metadata(&target).expect("stat target before").ino();
    let bytes_before = fs::read(&target).expect("read target before");

    // Simulate a second launcher that classified packed-refs as a regular file before the first
    // launcher relocated it and released common/packed-refs.lock.
    let outcome = super::relocate_regular_file(&common, &packed_refs);

    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");
    assert!(!common.join("packed-refs.lock").exists());
    let ino_after = fs::metadata(&target).expect("stat target after").ino();
    assert_eq!(ino_after, ino_before, "target file must not be rewritten");
    assert_eq!(fs::read(&target).expect("read target after"), bytes_before);
}

#[test]
fn prepare_packed_refs_reports_failed_and_cleans_up_lock_when_relocation_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());
    git_ok(dir.path(), &["tag", "v1"]);
    git_ok(dir.path(), &["pack-refs", "--all"]);

    let common = dir.path().join(".git");
    let packed_refs = common.join("packed-refs");
    let original = fs::read(&packed_refs).expect("read original packed-refs");
    // Block packed-refs.d directory creation with a regular file so relocation fails after locking.
    fs::write(common.join("packed-refs.d"), b"blocker").expect("write blocker");

    let outcome = prepare_packed_refs(&common);

    assert!(
        matches!(
            outcome,
            PackedRefsOutcome::Failed {
                operation: "create packed-refs.d",
                ..
            }
        ),
        "got {outcome:?}"
    );
    assert!(
        !common.join("packed-refs.lock").exists(),
        "lockfile must be removed on failure"
    );
    assert!(
        fs::symlink_metadata(&packed_refs)
            .expect("lstat packed-refs")
            .file_type()
            .is_file()
    );
    assert_eq!(fs::read(&packed_refs).expect("read packed-refs"), original);
}

#[test]
fn relocate_regular_file_rechecks_under_lock_and_creates_symlink_when_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());

    let common = dir.path().join(".git");
    let packed_refs = common.join("packed-refs");
    assert!(!packed_refs.exists());

    let outcome = super::relocate_regular_file(&common, &packed_refs);

    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");
    assert_eq!(
        fs::read_link(&packed_refs).expect("read symlink"),
        Path::new("packed-refs.d/packed-refs")
    );
    assert!(common.join("packed-refs.d").is_dir());
    assert!(!common.join("packed-refs.lock").exists());
}

#[test]
fn relocate_regular_file_rechecks_under_lock_and_refuses_unexpected_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());

    let common = dir.path().join(".git");
    let packed_refs = common.join("packed-refs");
    let foreign_target = common.join("other-packed-refs");
    fs::write(&foreign_target, b"foreign").expect("write foreign target");
    symlink("other-packed-refs", &packed_refs).expect("create foreign symlink");

    let outcome = super::relocate_regular_file(&common, &packed_refs);

    assert!(matches!(outcome, PackedRefsOutcome::Unexpected), "got {outcome:?}");
    assert_eq!(
        fs::read_link(&packed_refs).expect("read foreign symlink"),
        Path::new("other-packed-refs")
    );
    assert_eq!(fs::read(&foreign_target).expect("read foreign target"), b"foreign");
    assert!(!common.join("packed-refs.d").exists());
    assert!(!common.join("packed-refs.lock").exists());
}

#[test]
fn prepare_packed_refs_preserves_original_file_permissions() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo_with_commit(dir.path());
    git_ok(dir.path(), &["tag", "v1"]);
    git_ok(dir.path(), &["pack-refs", "--all"]);

    let common = dir.path().join(".git");
    let packed_refs = common.join("packed-refs");
    fs::set_permissions(&packed_refs, fs::Permissions::from_mode(0o644)).expect("chmod 0644");

    let outcome = prepare_packed_refs(&common);

    assert!(matches!(outcome, PackedRefsOutcome::Ready), "got {outcome:?}");
    let target = common.join("packed-refs.d/packed-refs");
    let mode = fs::metadata(&target).expect("stat target").permissions().mode() & 0o777;
    assert_eq!(mode, 0o644, "relocated packed-refs must keep original mode");
}
