//! The owner's runtime credential is removed from every collected artifact.

use super::*;

#[tokio::test]
async fn owner_file_contents_are_cut_from_collected_bytes_and_daemon_diagnostics() {
    let (_dir, home, args) = fixture();
    let owner = "f00d".repeat(16);
    std::fs::write(home.root().join("control.token"), &owner).unwrap();
    let task = "task-20261117-120000-a1b2".parse().unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    let mut bytes = vec![0, 0xff];
    bytes.extend_from_slice(owner.as_bytes());
    std::fs::write(home.task_dir(&task).join("prompt.md"), &bytes).unwrap();
    let result = execute_debug(&home, args, Some(Err(format!("failed {owner}"))), &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(result.bundle_dir.join("tasks").join(task.as_str()).join("prompt.md")).unwrap(),
        b"\x00\xff<cut>"
    );
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("failed <cut>"));
    assert!(!summary.contains(&owner));
    assert_eq!(
        std::fs::read_to_string(home.root().join("control.token")).unwrap(),
        owner
    );
}

#[tokio::test]
async fn an_unreadable_owner_file_prevents_creating_a_bundle_that_could_leak_it() {
    let (_dir, home, args) = fixture();
    let path = home.root().join("control.token");
    std::fs::create_dir(&path).unwrap();
    let error = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap_err();
    assert!(matches!(error, DebugRuntimeError::Input { path: actual, .. } if actual == path));
}
