use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Secrets};

use super::{check_environment, write_file};
use crate::git::CommitIdentity;
use crate::run::RunError;
use crate::store::HOME_VARIABLE;

#[test]
fn check_environment_has_the_agents_secrets_path_and_home_but_no_daemon_secret() {
    let secrets = Secrets::parse(
        "github_token = \"ghp_example\"\n[agent_env]\nAGENT_KEY = \"agent-value\"\n[notification_env]\nNOTIFY_KEY = \"notify-value\"\n",
        0o600,
    )
    .expect("secrets");
    let identity = CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None);
    let binary_dir = AbsolutePath::from_str("/opt/agent/bin").expect("binary dir");

    let env =
        check_environment(&secrets, &binary_dir, &[], Path::new("/home/h/.agents"), &identity).expect("environment");
    let map: BTreeMap<String, String> = env.into_iter().collect();

    assert_eq!(map.get("AGENT_KEY").map(String::as_str), Some("agent-value"));
    assert_eq!(
        map.get("PATH").map(|path| path.split(':').next()),
        Some(Some("/opt/agent/bin"))
    );
    assert_eq!(map.get(HOME_VARIABLE).map(String::as_str), Some("/home/h/.agents"));
    assert!(
        !map.contains_key("NOTIFY_KEY"),
        "a notification secret is not given to a check"
    );
}

#[tokio::test]
async fn write_file_replaces_the_target_atomically_with_mode_600() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nested").join("mcp.json");

    write_file(&path, "old").await.expect("write old");
    let mut old_handle = std::fs::File::open(&path).expect("open old file");

    write_file(&path, "new").await.expect("write new");

    let mut seen_old = String::new();
    old_handle.read_to_string(&mut seen_old).expect("read old handle");
    assert_eq!(seen_old, "old");

    let seen_new = std::fs::read_to_string(&path).expect("read new path");
    assert_eq!(seen_new, "new");

    let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn write_file_leaves_only_the_target_in_its_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("prompt.md");

    write_file(&path, "hello — żółć\n").await.expect("write");

    let mut entries: Vec<OsString> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![OsString::from("prompt.md")]);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "hello — żółć\n");
    let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn write_file_over_a_directory_returns_lay_down_and_leaves_no_temp_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("session-prompt.md");
    std::fs::create_dir(&target).expect("create target dir");

    let err = write_file(&target, "prompt")
        .await
        .expect_err("a directory cannot be replaced by a file");

    assert!(
        matches!(&err, RunError::LayDown { path, .. } if *path == target),
        "{err:?}"
    );
    let mut entries: Vec<OsString> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![OsString::from("session-prompt.md")]);
}
