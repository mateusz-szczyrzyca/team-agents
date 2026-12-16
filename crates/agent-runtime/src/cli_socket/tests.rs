use super::{ensure_private_leaf, ensure_private_root};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::Path;

/// Mode bits of a directory private to its owner.
const PRIVATE: u32 = 0o700;

/// Mode bits of the permissions of a file: the low nine bits.
const PERMISSION_BITS: u32 = 0o777;

#[tokio::test]
async fn a_root_behind_a_link_is_refused_and_nothing_is_created_behind_it() {
    let base = tempfile::tempdir().expect("temp dir");
    let elsewhere = base.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("create target");
    let root = base.path().join("tam");
    symlink(&elsewhere, &root).expect("link the root");

    let result = ensure_private_leaf(&root.join("task"), &root, base.path()).await;

    let err = result.expect_err("a root that is a link is refused");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(!elsewhere.join("task").exists(), "nothing is created behind the link");
}

#[tokio::test]
async fn an_existing_root_with_access_for_other_users_is_refused() {
    let base = tempfile::tempdir().expect("temp dir");
    let root = base.path().join("tam");
    std::fs::create_dir(&root).expect("create root");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("open the root");

    let err = ensure_private_root(&root, base.path())
        .await
        .expect_err("a root open to other users is refused");

    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
}

#[tokio::test]
async fn a_new_leaf_under_a_private_root_is_created_private() {
    let base = tempfile::tempdir().expect("temp dir");
    let root = base.path().join("tam");
    let leaf = root.join("task");

    ensure_private_leaf(&leaf, &root, base.path())
        .await
        .expect("a private leaf is created");

    assert_eq!(mode_of(&root), PRIVATE);
    assert_eq!(mode_of(&leaf), PRIVATE);
}

#[tokio::test]
async fn a_file_in_the_place_of_the_leaf_is_refused() {
    let base = tempfile::tempdir().expect("temp dir");
    let root = base.path().join("tam");
    let leaf = root.join("task");
    std::fs::create_dir(&root).expect("create root");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(PRIVATE)).expect("private root");
    std::fs::write(&leaf, b"not a directory").expect("write a file");

    let err = ensure_private_leaf(&leaf, &root, base.path())
        .await
        .expect_err("a file where the leaf belongs is refused");

    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
}

/// The permission bits of `path`.
fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).expect("metadata").mode() & PERMISSION_BITS
}
