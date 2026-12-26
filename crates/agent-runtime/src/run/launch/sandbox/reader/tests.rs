//! Reader discovery tests use only isolated filesystem fixtures.
use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
fn abs(path: &std::path::Path) -> AbsolutePath {
    path.to_str().unwrap().parse().unwrap()
}
#[tokio::test]
async fn an_unresolved_program_name_is_logged_once_and_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("żółw");
    fs::write(&file, b"program").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&file, dir.path().join("alias")).unwrap();
    let names = ["missing", "missing", "żółw", "alias"].map(|s| s.parse().unwrap());
    let result = resolve(&names, &[abs(dir.path())]).await.unwrap();
    assert_eq!(result.paths, vec![abs(&file)]);
    assert_eq!(result.missing, ["missing"]);
    let result = resolve(&[file.to_str().unwrap().parse().unwrap()], &[]).await.unwrap();
    assert_eq!(result.paths, vec![abs(&file)]);
    assert_eq!(result.missing, Vec::<String>::new());
}
#[tokio::test]
async fn reader_libraries_split_ancestors_and_skip_closed_directory_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("lib");
    let closed = root.join("git-core");
    fs::create_dir_all(&closed).unwrap();
    let library = root.join("liballowed.so");
    fs::write(&library, b"library").unwrap();
    symlink(&closed, root.join("alias")).unwrap();
    symlink(&root, root.join("cycle")).unwrap();
    symlink(root.join("absent"), root.join("broken")).unwrap();
    assert_eq!(
        readable_places(LibraryPlaces {
            roots: &[root.clone(), dir.path().join("missing")],
            closed: &[closed]
        })
        .await
        .unwrap(),
        vec![abs(&library)]
    );
}
#[tokio::test]
async fn reader_library_root_inside_a_closed_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let closed = dir.path().join("programs");
    let root = closed.join("libraries");
    fs::create_dir_all(&root).unwrap();
    let error = readable_places(LibraryPlaces {
        roots: std::slice::from_ref(&root),
        closed: std::slice::from_ref(&closed),
    })
    .await
    .unwrap_err();
    assert!(matches!(error, RunError::ReaderClosedPlace { path, closed: found } if path == root && found == closed));
}
#[tokio::test]
async fn a_program_inside_a_writable_grant_refuses_the_rules() {
    let dir = tempfile::tempdir().unwrap();
    let writable = dir.path().join("task");
    fs::create_dir(&writable).unwrap();
    let program = writable.join("tool");
    fs::write(&program, "tool").unwrap();
    let alias = dir.path().join("alias");
    symlink(&writable, &alias).unwrap();
    let error = refuse_writable_places(WritablePlaces {
        programs: &[abs(&program)],
        writable: &[abs(&alias)],
    })
    .await
    .unwrap_err();
    assert!(
        matches!(error, RunError::ReaderWritableProgram { program: found, place } if found == program && place == writable)
    );
    refuse_writable_places(WritablePlaces {
        programs: &[abs(&program)],
        writable: &[abs(&writable.join("other"))],
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reader_resolution_skips_directories_and_nonexecutable_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let early = dir.path().join("early");
    let later = dir.path().join("later");
    fs::create_dir_all(early.join("directory")).unwrap();
    fs::create_dir(&later).unwrap();
    fs::write(early.join("not-executable"), "data").unwrap();
    for name in ["directory", "not-executable"] {
        let file = later.join(name);
        fs::write(&file, "program").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let names = ["directory", "not-executable"].map(|s| s.parse().unwrap());
    let result = resolve(&names, &[abs(&early), abs(&later)]).await.unwrap();
    assert_eq!(
        result.paths,
        vec![abs(&later.join("directory")), abs(&later.join("not-executable"))]
    );
    assert_eq!(result.missing, Vec::<String>::new());
    let result = resolve(&names, &[abs(&early)]).await.unwrap();
    assert_eq!(result.paths, Vec::<AbsolutePath>::new());
    assert_eq!(result.missing, ["directory", "not-executable"]);
}

#[derive(Clone)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|error| io::Error::other(error.to_string()))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn reader_missing_program_emits_one_warning_per_distinct_name() {
    let dir = tempfile::tempdir().unwrap();
    let names = ["missing", "missing", "żółw"].map(|s| s.parse().unwrap());
    let programs = resolve(&names, &[abs(dir.path())]).await.unwrap();
    let captured = Captured(std::sync::Arc::default());
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        programs.log_missing(&"task-20261226-010000-abcd".parse().unwrap());
    });
    let bytes = captured.0.lock().unwrap();
    let output = std::str::from_utf8(&bytes).unwrap();
    assert_eq!(output.matches("reader_program_missing").count(), 2);
    assert_eq!(output.matches("program=missing").count(), 1);
    assert_eq!(output.matches("program=żółw").count(), 1);
    assert_eq!(output.matches("task=task-20261226-010000-abcd").count(), 2);
}

#[tokio::test]
async fn reader_rules_resolve_files_and_keep_path_folders_closed() {
    use agent_core::sandbox::{AgentSandboxConfig, RunEnvironment, TaskPlaces};
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    for name in ["custom", "codex"] {
        let file = bin.join(name);
        fs::write(&file, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let task = TaskPlaces {
        worktree: Some(abs(&dir.path().join("work"))),
        task_dir: abs(&dir.path().join("task")),
        git_common_dir: None,
        git_worktree_dir: None,
        repo_checkout: None,
        agent: None,
        bus_dir: abs(&dir.path().join("bus")),
        teammate_places: Vec::new(),
        teammate_entries: Vec::new(),
    };
    let env = RunEnvironment {
        home: abs(dir.path()),
        agents_home: abs(&dir.path().join("agents")),
        temp_dir: abs(&dir.path().join("task/tmp")),
        path_dirs: vec![abs(&bin)],
        resolved_binaries: Vec::new(),
    };
    let agent = AgentSandboxConfig {
        cli: agent_core::kinds::CliKind::Codex,
        mode: agent_core::config::SandboxMode::Full,
        extra_writable: Vec::new(),
        extra_readable: Vec::new(),
        account_env: std::collections::BTreeMap::from([(
            "CODEX_HOME".parse().unwrap(),
            dir.path().join("state").to_str().unwrap().to_owned(),
        )]),
        signing_key: None,
    };
    let rules = rules(
        &task,
        &agent,
        &env,
        &["custom".parse().unwrap()],
        &"task-20261226-010000-abcd".parse().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(&rules).unwrap()["executable"],
        serde_json::json!([bin.join("custom"), bin.join("codex")])
    );
    for place in rules.readable().unwrap() {
        assert!(!bin.starts_with(place.as_path()), "{place:?} reopens PATH");
    }
    assert_eq!(rules.writable(), &[abs(&dir.path().join("state"))]);
    assert_eq!(rules.writable_no_remove().first(), Some(&task.task_dir));
}

#[tokio::test]
async fn reader_rule_assembly_logs_each_missing_name_once() {
    use agent_core::sandbox::{AgentSandboxConfig, RunEnvironment, TaskPlaces};
    let dir = tempfile::tempdir().unwrap();
    let task = TaskPlaces {
        worktree: Some(abs(&dir.path().join("work"))),
        task_dir: abs(&dir.path().join("task")),
        git_common_dir: None,
        git_worktree_dir: None,
        repo_checkout: None,
        agent: None,
        bus_dir: abs(&dir.path().join("bus")),
        teammate_places: Vec::new(),
        teammate_entries: Vec::new(),
    };
    let env = RunEnvironment {
        home: abs(dir.path()),
        agents_home: abs(&dir.path().join("agents")),
        temp_dir: abs(&dir.path().join("task/tmp")),
        path_dirs: vec![abs(&dir.path().join("bin"))],
        resolved_binaries: Vec::new(),
    };
    let agent = AgentSandboxConfig {
        cli: agent_core::kinds::CliKind::Codex,
        mode: agent_core::config::SandboxMode::Full,
        extra_writable: Vec::new(),
        extra_readable: Vec::new(),
        account_env: std::collections::BTreeMap::new(),
        signing_key: None,
    };
    let captured = Captured(std::sync::Arc::default());
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    rules(
        &task,
        &agent,
        &env,
        &[
            "missing".parse().unwrap(),
            "missing".parse().unwrap(),
            "żółw".parse().unwrap(),
        ],
        &"task-20261226-010000-abcd".parse().unwrap(),
    )
    .await
    .unwrap();
    let bytes = captured.0.lock().unwrap();
    let output = std::str::from_utf8(&bytes).unwrap();
    assert_eq!(output.matches("program=missing").count(), 1);
    assert_eq!(output.matches("program=żółw").count(), 1);
}

#[tokio::test]
async fn reader_library_symlinks_cannot_reopen_ancestors_or_outside_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("lib");
    let closed = root.join("programs");
    fs::create_dir_all(&closed).unwrap();
    let library = root.join("library.so");
    fs::write(&library, b"library").unwrap();
    let secret = dir.path().join("private");
    fs::create_dir(&secret).unwrap();
    fs::write(secret.join("secret"), b"private").unwrap();
    symlink(dir.path(), root.join("up")).unwrap();
    symlink(&secret, root.join("outside")).unwrap();
    assert_eq!(
        readable_places(LibraryPlaces {
            roots: &[root],
            closed: &[closed]
        })
        .await
        .unwrap(),
        vec![abs(&library)]
    );
}

#[tokio::test]
async fn reader_rules_refuse_empty_or_relative_toolchain_paths() {
    use agent_core::sandbox::{AgentSandboxConfig, RunEnvironment, TaskPlaces};
    let dir = tempfile::tempdir().unwrap();
    let task = TaskPlaces {
        worktree: Some(abs(&dir.path().join("work"))),
        task_dir: abs(&dir.path().join("task")),
        git_common_dir: None,
        git_worktree_dir: None,
        repo_checkout: None,
        agent: None,
        bus_dir: abs(&dir.path().join("bus")),
        teammate_places: Vec::new(),
        teammate_entries: Vec::new(),
    };
    let env = RunEnvironment {
        home: abs(dir.path()),
        agents_home: abs(&dir.path().join("agents")),
        temp_dir: abs(&dir.path().join("task/tmp")),
        path_dirs: vec![abs(&dir.path().join("bin"))],
        resolved_binaries: Vec::new(),
    };
    for key in ["RUSTUP_HOME", "GOROOT"] {
        for value in ["", "relative/toolchain"] {
            let agent = AgentSandboxConfig {
                cli: agent_core::kinds::CliKind::Codex,
                mode: agent_core::config::SandboxMode::Full,
                extra_writable: Vec::new(),
                extra_readable: Vec::new(),
                signing_key: None,
                account_env: std::collections::BTreeMap::from([(key.parse().unwrap(), value.to_owned())]),
            };
            let result = rules(&task, &agent, &env, &[], &"task-20261226-010000-abcd".parse().unwrap()).await;
            assert!(
                matches!(result, Err(RunError::Path { path, .. }) if path == std::path::Path::new(value)),
                "{key}={value}"
            );
        }
    }
}

#[tokio::test]
async fn reader_discovers_system_go_and_versioned_toolchain_folders() {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    for name in ["go", "go-1.24", "other"] {
        fs::create_dir_all(lib.join(name)).unwrap();
    }
    symlink(lib.join("go-1.24"), lib.join("go-1.25")).unwrap();
    let mut actual = go_toolchain_folders(&lib).await.unwrap();
    actual.sort();
    assert_eq!(actual, ["go", "go-1.24", "go-1.25"].map(|name| lib.join(name)));
    assert_eq!(
        go_toolchain_folders(&dir.path().join("absent")).await.unwrap(),
        Vec::<PathBuf>::new()
    );
}
