//! Atomic private owner-file rotation and cleanup in an isolated home.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;

use agent_core::protocol::ControlToken;
use agent_runtime::control_tokens::{TokenError, remove_owner, write_owner};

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
