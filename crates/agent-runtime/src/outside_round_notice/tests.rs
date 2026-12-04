//! Task-local notification bookkeeping, including old installations and broken files.
use std::os::unix::fs::PermissionsExt;

use super::*;

#[tokio::test]
async fn a_claim_without_a_previous_run_is_distinct_from_no_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("task");
    assert_eq!(read(&path).await.unwrap(), None);
    let claimed = Record {
        after: None,
        rearmed_by: None,
    };
    write(&path, &claimed).await.unwrap();
    assert_eq!(read(&path).await.unwrap(), Some(claimed));
}

#[tokio::test]
async fn a_pending_rearm_and_the_previous_claim_survive_an_atomic_replace() {
    let dir = tempfile::tempdir().unwrap();
    let claimed = Record {
        after: Some("run-20261111-153001-q1w2".parse().unwrap()),
        rearmed_by: None,
    };
    write(dir.path(), &claimed).await.unwrap();
    let rearmed = Record {
        rearmed_by: Some("run-20261111-153001-a1b2".parse().unwrap()),
        ..claimed
    };
    write(dir.path(), &rearmed).await.unwrap();
    assert_eq!(read(dir.path()).await.unwrap(), Some(rearmed));
    assert_eq!(
        std::fs::metadata(dir.path().join("outside-round-notice.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test]
async fn invalid_oversized_and_unreadable_records_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outside-round-notice.json");
    std::fs::write(&path, "{").unwrap();
    assert!(matches!(read(dir.path()).await, Err(NoticeError::Parse { .. })));
    std::fs::write(&path, " ".repeat(4097)).unwrap();
    assert!(matches!(
        read(dir.path()).await,
        Err(NoticeError::Read {
            source: crate::text_file::TextFileError::TooLarge { .. },
            ..
        })
    ));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(read(dir.path()).await, Err(NoticeError::Read { .. })));
}

#[tokio::test]
async fn a_blocked_task_directory_and_failed_replace_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "file").unwrap();
    let claimed = Record {
        after: None,
        rearmed_by: None,
    };
    assert!(matches!(
        write(&path, &claimed).await,
        Err(NoticeError::Directory { .. })
    ));
    std::fs::create_dir(dir.path().join("outside-round-notice.json")).unwrap();
    assert!(matches!(write(dir.path(), &claimed).await, Err(NoticeError::Write(_))));
}

#[tokio::test]
async fn remove_on_a_present_record_leaves_no_file_and_read_gives_none() {
    let dir = tempfile::tempdir().unwrap();
    let claimed = Record {
        after: Some("run-20261111-153001-q1w2".parse().unwrap()),
        rearmed_by: None,
    };
    write(dir.path(), &claimed).await.unwrap();
    assert!(dir.path().join("outside-round-notice.json").try_exists().unwrap());
    remove(dir.path()).await.unwrap();
    assert_eq!(read(dir.path()).await.unwrap(), None);
    assert!(!dir.path().join("outside-round-notice.json").try_exists().unwrap());
}

#[tokio::test]
async fn remove_on_a_missing_record_is_ok() {
    let dir = tempfile::tempdir().unwrap();
    remove(dir.path()).await.unwrap();
}

#[tokio::test]
async fn a_record_that_cannot_be_removed_is_reported_as_a_removal_failure_with_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    std::fs::create_dir(&path).unwrap();

    let error = remove(dir.path()).await.unwrap_err();

    assert!(matches!(&error, NoticeError::Remove { path: failed, .. } if *failed == path));
}

#[tokio::test]
async fn disarm_rewrites_a_record_in_a_directory_that_cannot_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    let run: RunId = "run-20261111-153001-q1w2".parse().unwrap();
    let claimed = Record {
        after: Some(run.clone()),
        rearmed_by: None,
    };
    write(dir.path(), &claimed).await.unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

    let outcome = disarm(dir.path()).await;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

    outcome.unwrap();
    assert_eq!(
        read(dir.path()).await.unwrap(),
        Some(Record {
            after: Some(run.clone()),
            rearmed_by: Some(run),
        })
    );
}

#[tokio::test]
async fn disarm_leaves_a_missing_record_and_a_record_without_a_run_as_they_are() {
    let dir = tempfile::tempdir().unwrap();
    disarm(dir.path()).await.unwrap();
    assert_eq!(read(dir.path()).await.unwrap(), None);

    let no_run = Record {
        after: None,
        rearmed_by: None,
    };
    write(dir.path(), &no_run).await.unwrap();
    disarm(dir.path()).await.unwrap();
    assert_eq!(read(dir.path()).await.unwrap(), Some(no_run));
}
