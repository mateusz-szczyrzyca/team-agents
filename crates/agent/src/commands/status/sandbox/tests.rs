use std::fs;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_runtime::store::Home;

use super::line;

fn task_id() -> TaskId {
    TaskId::from_str("task-20261209-100000-s1s2").expect("task id")
}

fn temp_home() -> (tempfile::TempDir, Home) {
    let dir = tempfile::tempdir().expect("tempdir");
    let abs = AbsolutePath::from_str(dir.path().to_str().expect("utf8")).expect("abs");
    let home = Home::new(&abs);
    (dir, home)
}

#[test]
fn sandbox_line_is_empty_when_status_file_is_absent() {
    let (_dir, home) = temp_home();
    assert_eq!(line(&home, &task_id()), "");
}

#[test]
fn sandbox_line_returns_recorded_protections_with_trailing_newline() {
    let (_dir, home) = temp_home();
    let task = task_id();
    let path = home.sandbox_status_file(&task);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, "sandbox: full (files, signals, abstract_sockets)\n").expect("write");

    assert_eq!(line(&home, &task), "sandbox: full (files, signals, abstract_sockets)\n");
}

#[test]
fn sandbox_line_reports_unreadable_status_file() {
    let (_dir, home) = temp_home();
    let task = task_id();
    let path = home.sandbox_status_file(&task);
    fs::create_dir_all(&path).expect("mkdir as dir to force read error");

    let rendered = line(&home, &task);
    assert!(rendered.starts_with("sandbox: cannot be read ("), "{rendered:?}");
    assert!(rendered.ends_with(")\n"), "{rendered:?}");
}

#[test]
fn sandbox_line_bounds_oversized_status_file() {
    let (_dir, home) = temp_home();
    let task = task_id();
    let path = home.sandbox_status_file(&task);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, "a".repeat(8192)).expect("write");

    let rendered = line(&home, &task);
    assert!(rendered.starts_with("sandbox: cannot be read ("), "{rendered:?}");
    assert!(rendered.ends_with(")\n"), "{rendered:?}");
    assert!(
        rendered.len() < 256,
        "bounded message expected, got {} bytes",
        rendered.len()
    );
}
