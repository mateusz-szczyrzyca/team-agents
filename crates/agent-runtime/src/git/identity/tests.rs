use super::*;

#[test]
fn verification_records_have_a_separate_key_for_each_gate() {
    let root = tempfile::tempdir().unwrap();
    let home = Home::new(&root.path().to_str().unwrap().parse().unwrap());
    let task = "task-20261211-000000-test";
    for number in ["1", "2"] {
        let worktree = home.root().join("verify").join(task).join(number).join(task);
        let expected = home
            .root()
            .join("bus-host/identity/verify")
            .join(task)
            .join(number)
            .join(format!("{task}.json"));

        let actual = record_path(&home, &worktree);

        assert!(matches!(&actual, Ok(path) if *path == expected), "{actual:?}");
    }
}

#[test]
fn task_git_verification_record_keys_refuse_invalid_layouts() {
    let root = tempfile::tempdir().unwrap();
    let home = Home::new(&root.path().to_str().unwrap().parse().unwrap());
    for key in [
        "task/1/other",
        "task/0/task",
        "task/01/task",
        "task/abc/task",
        "task/4294967296/task",
        "task/1/task/extra",
        "task/1",
        "task/../task",
    ] {
        let error = record_path(&home, &home.root().join("verify").join(key)).unwrap_err();
        assert!(matches!(error, IdentityError::File(source) if source.kind() == io::ErrorKind::InvalidInput));
    }
}

#[test]
fn task_git_existing_record_keys_keep_their_protected_location() {
    let root = tempfile::tempdir().unwrap();
    let home = Home::new(&root.path().to_str().unwrap().parse().unwrap());
    let worktree = home.worktrees_dir().join("repo/task");
    assert_eq!(
        record_path(&home, &worktree).unwrap(),
        home.root().join("bus-host/identity/repo/task.json")
    );
}

#[test]
fn check_and_census_verification_records_have_isolated_keys() {
    let root = tempfile::tempdir().unwrap();
    let home = Home::new(&root.path().to_str().unwrap().parse().unwrap());
    let task = "task-20261211-000000-test";
    for dir in ["check-1234-0", "check-1234-1"] {
        let worktree = home.root().join("verify").join(task).join(dir).join(task);
        let expected = home
            .root()
            .join("bus-host/identity/verify")
            .join(task)
            .join(dir)
            .join(format!("{task}.json"));
        let actual = record_path(&home, &worktree);
        assert!(matches!(&actual, Ok(path) if *path == expected), "{actual:?}");
    }
    for attempt in ["0123456789abcdef.attempt-0", "0123456789abcdef.attempt-1"] {
        let worktree = home
            .root()
            .join("verify/census")
            .join(attempt)
            .join("work")
            .join(attempt);
        let expected = home
            .root()
            .join("bus-host/identity/verify/census")
            .join(attempt)
            .join("work")
            .join(format!("{attempt}.json"));
        let actual = record_path(&home, &worktree);
        assert!(matches!(&actual, Ok(path) if *path == expected), "{actual:?}");
    }
    for invalid in [
        "task/check-01-0/task",
        "task/check-1234-01/task",
        "task/check-1234-0/other",
        "census/commit.attempt-0/work/other",
        "census/commit.attempt-01/work/commit.attempt-01",
        "census/commit/work/commit",
    ] {
        let error = record_path(&home, &home.root().join("verify").join(invalid)).unwrap_err();
        assert!(
            matches!(error, IdentityError::File(source) if source.kind() == io::ErrorKind::InvalidInput),
            "expected InvalidInput for {invalid}"
        );
    }
}
