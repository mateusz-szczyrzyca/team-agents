//! Atomic private owner-file rotation and cleanup in an isolated home.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;

use agent_core::ids::SupervisorName;
use agent_core::protocol::ControlToken;
use agent_runtime::control_tokens::{TokenError, remove_owner, write_owner, write_supervisor_tokens};

#[test]
fn owner_file_is_private_rotates_atomically_and_is_removed() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("control.token");
    let first = ControlToken::new("ab".repeat(32));
    write_owner(home.path(), &first).unwrap();
    assert_eq!(fs::read_to_string(&path).ok().as_deref(), Some(first.expose()));
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    // An open descriptor keeps the old inode when the complete replacement is renamed.
    let old = fs::File::open(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let second = ControlToken::new("cd".repeat(32));
    write_owner(home.path(), &second).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), second.expose());
    assert_eq!(
        fs::read_to_string(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&old))).unwrap(),
        first.expose()
    );
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    remove_owner(home.path()).unwrap();
    assert!(!path.try_exists().unwrap());
    remove_owner(home.path()).unwrap();
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn owner_file_errors_keep_the_destination_and_filesystem_cause() {
    let home = tempfile::tempdir().unwrap();
    let missing = home.path().join("missing");
    let token = ControlToken::new("ef".repeat(32));
    let error = write_owner(&missing, &token).unwrap_err();
    assert!(
        matches!(error, TokenError::Write { path, source } if path == missing.join("control.token") && source.kind() == io::ErrorKind::NotFound)
    );
    fs::create_dir(home.path().join("control.token")).unwrap();
    let error = write_owner(home.path(), &token).unwrap_err();
    assert!(matches!(error, TokenError::Write { path, .. } if path == home.path().join("control.token")));
    let error = remove_owner(home.path()).unwrap_err();
    assert!(matches!(error, TokenError::Remove { path, .. } if path == home.path().join("control.token")));
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 1);
}

#[cfg(test)]
fn supervisor_name(text: &str) -> SupervisorName {
    text.parse().unwrap()
}

#[cfg(test)]
fn supervisor_tokens(entries: &[(&str, &str)]) -> BTreeMap<SupervisorName, ControlToken> {
    entries
        .iter()
        .map(|(name, token)| (supervisor_name(name), ControlToken::new((*token).to_owned())))
        .collect()
}

#[cfg(test)]
fn mode(path: &std::path::Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn supervisor_tokens_are_private_rotated_atomically_and_stale_directories_are_removed() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("supervisors");
    let alpha_dir = root.join("alpha");
    let beta_dir = root.join("beta");
    let alpha_file = alpha_dir.join("token");
    let beta_file = beta_dir.join("token");

    let first = supervisor_tokens(&[("alpha", "aa"), ("beta", "bb")]);
    write_supervisor_tokens(home.path(), &first).unwrap();
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&alpha_dir), 0o700);
    assert_eq!(mode(&beta_dir), 0o700);
    assert_eq!(mode(&alpha_file), 0o600);
    assert_eq!(mode(&beta_file), 0o600);
    assert_eq!(fs::read_to_string(&alpha_file).unwrap(), "aa");
    assert_eq!(fs::read_to_string(&beta_file).unwrap(), "bb");

    let old = fs::File::open(&alpha_file).unwrap();
    fs::set_permissions(&alpha_file, fs::Permissions::from_mode(0o644)).unwrap();
    let rotated = supervisor_tokens(&[("alpha", "cc")]);
    write_supervisor_tokens(home.path(), &rotated).unwrap();
    assert_eq!(fs::read_to_string(&alpha_file).unwrap(), "cc");
    assert_eq!(
        fs::read_to_string(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&old))).unwrap(),
        "aa"
    );
    assert_eq!(mode(&alpha_file), 0o600);
    assert!(
        !beta_dir.try_exists().unwrap(),
        "a removed supervisor loses its directory"
    );

    let none = BTreeMap::new();
    write_supervisor_tokens(home.path(), &none).unwrap();
    assert!(
        !root.try_exists().unwrap(),
        "without supervisors no token directory remains"
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn supervisor_token_errors_keep_the_destination_and_filesystem_cause() {
    let home = tempfile::tempdir().unwrap();
    let tokens = supervisor_tokens(&[("alpha", "aa")]);
    let missing = home.path().join("missing");
    let error = write_supervisor_tokens(&missing, &tokens).unwrap_err();
    assert!(matches!(
        error,
        TokenError::SupervisorWrite { path, source }
            if path == missing.join("supervisors") && source.kind() == io::ErrorKind::NotFound
    ));

    let root = home.path().join("supervisors");
    fs::write(&root, "not a directory").unwrap();
    let error = write_supervisor_tokens(home.path(), &tokens).unwrap_err();
    assert!(matches!(
        error,
        TokenError::SupervisorWrite { path, .. } if path == root
    ));
    fs::remove_file(&root).unwrap();

    fs::create_dir_all(root.join("alpha").join("token")).unwrap();
    let error = write_supervisor_tokens(home.path(), &tokens).unwrap_err();
    assert!(matches!(
        error,
        TokenError::SupervisorWrite { path, .. } if path == root.join("alpha").join("token")
    ));
}

#[test]
fn writing_supervisor_tokens_with_none_into_a_fresh_home_creates_no_directory() {
    let home = tempfile::tempdir().unwrap();
    write_supervisor_tokens(home.path(), &BTreeMap::new()).unwrap();
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn supervisor_token_writing_tightens_existing_directory_modes_and_removes_stray_entries() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("supervisors");
    let alpha_dir = root.join("alpha");
    fs::create_dir_all(&alpha_dir).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&alpha_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(alpha_dir.join("token"), "old").unwrap();
    fs::write(root.join("stray-file"), "stray").unwrap();
    let bad_dir = root.join("Bad_Name");
    fs::create_dir_all(&bad_dir).unwrap();
    fs::write(bad_dir.join("keep"), "content").unwrap();

    let tokens = supervisor_tokens(&[("alpha", "aa")]);
    write_supervisor_tokens(home.path(), &tokens).unwrap();

    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&alpha_dir), 0o700);
    assert_eq!(mode(&alpha_dir.join("token")), 0o600);
    assert!(!root.join("stray-file").try_exists().unwrap());
    assert!(!bad_dir.try_exists().unwrap());
}

#[test]
fn supervisor_token_remove_error_keeps_the_stale_path() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("supervisors");
    fs::create_dir_all(&root).unwrap();
    let alpha_dir = root.join("alpha");
    fs::create_dir_all(&alpha_dir).unwrap();
    fs::write(alpha_dir.join("token"), "aa").unwrap();
    let stale_dir = root.join("stale");
    fs::create_dir(&stale_dir).unwrap();
    fs::write(stale_dir.join("keep"), "content").unwrap();
    fs::set_permissions(&stale_dir, fs::Permissions::from_mode(0o500)).unwrap();

    let tokens = supervisor_tokens(&[("alpha", "aa")]);
    let error = write_supervisor_tokens(home.path(), &tokens).unwrap_err();
    fs::set_permissions(&stale_dir, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(matches!(
        error,
        TokenError::SupervisorRemove { path, source }
            if path == stale_dir && source.kind() == io::ErrorKind::PermissionDenied
    ));
}

#[test]
fn supervisor_token_list_error_keeps_the_supervisors_path() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("supervisors");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o000)).unwrap();

    let error = write_supervisor_tokens(home.path(), &BTreeMap::new()).unwrap_err();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(matches!(
        error,
        TokenError::SupervisorList { path, source }
            if path == root && source.kind() == io::ErrorKind::PermissionDenied
    ));
}
