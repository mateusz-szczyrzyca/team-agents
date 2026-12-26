//! Exact filesystem policy for commit verification.

use super::{SandboxScope, VerificationPlaces, verification_rules};
use crate::config::AbsolutePath;
use crate::sandbox::cli_socket_root;

#[test]
fn verification_rules_allow_only_verification_places_and_request_all_scopes() {
    for directory in ["/agents/verify/task/1", "/agents/verify/zażółć/2"] {
        let places = VerificationPlaces {
            directory: directory.parse().expect("directory"),
            temporary: "/tmp/verification-42".parse().expect("temporary"),
            test_lock: ["/tmp/test.lock", "/tmp/test.lock.queue", "/tmp/test.lock.progress"]
                .map(|path| path.parse().expect("lock path")),
            null_device: "/dev/null".parse().expect("null device"),
        };
        let rules = verification_rules(&places);
        assert_eq!(rules.version(), 1);
        assert_eq!(rules.readable(), None);
        assert_eq!(rules.connectable(), []);
        assert_eq!(
            rules.writable(),
            [
                places.directory,
                places.temporary,
                places.null_device,
                places.test_lock[0].clone(),
                places.test_lock[1].clone(),
                places.test_lock[2].clone(),
                AbsolutePath::from_absolute(cli_socket_root()).expect("socket root"),
            ]
        );
        assert_eq!(
            rules.scopes(),
            [
                SandboxScope::Signals,
                SandboxScope::AbstractSockets,
                SandboxScope::UnixPaths
            ]
        );
    }
}

#[test]
fn verification_rules_grant_no_other_tasks_temporary_directory() {
    let places = VerificationPlaces {
        directory: "/agents/verify/task/1".parse().expect("directory"),
        temporary: "/tmp/v123".parse().expect("temporary"),
        test_lock: ["/tmp/test.lock", "/tmp/test.lock.queue", "/tmp/test.lock.progress"]
            .map(|path| path.parse().expect("lock path")),
        null_device: "/dev/null".parse().expect("null device"),
    };
    let rules = verification_rules(&places);
    let nested_daemon_dir = places.temporary.as_path().join("tam").join("task-nested");
    assert!(
        rules
            .writable()
            .iter()
            .any(|path| nested_daemon_dir.starts_with(path.as_path())),
        "the nested daemon's directory under the verification temporary directory must be writable"
    );
    let other_task_dir =
        AbsolutePath::from_absolute(cli_socket_root().join("task-other")).expect("another task's temporary directory");
    assert!(
        !rules
            .writable()
            .iter()
            .any(|path| other_task_dir.as_path().starts_with(path.as_path())),
        "verification rules must not grant another task's temporary directory: {:?}",
        rules.writable()
    );
}
