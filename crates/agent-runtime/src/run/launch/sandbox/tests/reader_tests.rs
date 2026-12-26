//! Reader launch wiring and pre-launch grant validation.
use super::*;
use crate::run::SandboxProfile;

async fn fixture(root: &Path) -> (EngineParts, RunJob, SandboxRunContext, ProcessSpec) {
    let work = root.join("work");
    let home = root.join("user");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&work)
        .status()
        .unwrap();
    assert!(status.success());
    let mut parts = make_parts(&root.join("agents"), &root.join("wrappers")).await;
    let config = format!(
        r#"
[agents.reader-1]
cli = "codex"
account = "fixture"
[accounts.fixture]
owner = "reader"
[accounts.fixture.env]
CODEX_HOME = "{}"
[tiers]
normal = ["reader-1"]
[binaries]
codex = "/usr/bin/true"
agent_path = ["/usr/bin", "/bin"]
[sandbox]
mode = "full"
[security]
level = "strict"
reader_programs = ["/usr/bin/true"]
"#,
        home.join("codex").display()
    );
    std::fs::write(root.join("config.toml"), &config).unwrap();
    parts.config = Arc::new(Config::from_toml_str(&config).unwrap());
    let job = RunJob {
        sandbox_profile: SandboxProfile::Reader,
        task: "task-20261226-010000-abcd".parse().unwrap(),
        run: "run-20261226-010000-abcd".parse().unwrap(),
        cli: agent_core::kinds::CliKind::Codex,
        model: None,
        extra_args: agent_core::config::CliArgs::default(),
        mode: crate::run::RunMode::New {
            session_id: "reader-session".parse().unwrap(),
        },
        prompt: String::new(),
        working_dir: abs(&work),
        identity: crate::run::CommitIdentity::new("reader".to_owned(), "reader@example.com".to_owned(), None),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    };
    let context = SandboxRunContext {
        agent: "reader-1".parse().unwrap(),
        teammate_places: Vec::new(),
        repo_checkout: None,
        base_branch: None,
    };
    let mut spec = sample_spec(&work);
    spec.program = "/usr/bin/true".parse().unwrap();
    spec.env
        .insert("HOME".parse().unwrap(), home.to_str().unwrap().to_owned());
    spec.env.insert(
        "CODEX_HOME".parse().unwrap(),
        home.join("codex").to_str().unwrap().to_owned(),
    );
    (parts, job, context, spec)
}
fn kernel() -> KernelSupport {
    KernelSupport::Landlock(crate::sandbox::LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: crate::sandbox::SupportedScopes {
            signals: true,
            abstract_sockets: true,
            unix_paths: true,
        },
    })
}
async fn prepare_rules(parts: &EngineParts, job: &RunJob, ctx: &SandboxRunContext, mut spec: ProcessSpec) -> String {
    let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
    prepare_sandbox(parts, job, &git, Some(ctx), Some(kernel()), None, &mut spec)
        .await
        .unwrap();
    tokio::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task))
        .await
        .unwrap()
}
#[tokio::test]
async fn a_reader_job_gets_independent_rules_at_launch() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, job, ctx, spec) = fixture(dir.path()).await;
    let text = prepare_rules(&parts, &job, &ctx, spec).await;
    let rules: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(rules["writable"], serde_json::json!([dir.path().join("user/codex")]));
    assert!(
        rules["writable_no_remove"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(parts.store.home().task_dir(&job.task)))
    );
    assert!(
        rules["executable"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(std::fs::canonicalize("/usr/bin/true").unwrap()))
    );
    assert!(
        rules["readable"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(job.working_dir.as_path()))
    );
    assert!(
        !rules["readable"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("/usr/bin"))
    );
}
#[tokio::test]
async fn reader_launch_tmpdir_is_granted_by_its_rules() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, job, ctx, mut spec) = fixture(dir.path()).await;
    let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
    prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec)
        .await
        .unwrap();
    let text = tokio::fs::read_to_string(parts.store.home().sandbox_rules_file(&job.task))
        .await
        .unwrap();
    let rules: serde_json::Value = serde_json::from_str(&text).unwrap();
    let expected = parts.store.home().task_dir(&job.task).join("tmp");
    let env_key = |name: &str| agent_core::config::EnvName::from_str(name).unwrap();
    for variable in ["TMPDIR", "TMP", "TEMP"] {
        assert_eq!(
            spec.env.get(&env_key(variable)).map(String::as_str),
            expected.to_str(),
            "{variable}"
        );
    }
    let grants = rules["writable_no_remove"].as_array().unwrap();
    assert!(
        grants.iter().any(|place| expected.starts_with(place.as_str().unwrap())),
        "the reader TMPDIR {expected:?} must be granted by writable_no_remove: {grants:?}"
    );
}

#[tokio::test]
async fn normal_rules_are_byte_for_byte_todays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, mut job, ctx, spec) = fixture(dir.path()).await;
    job.sandbox_profile = SandboxProfile::Standard;
    let strict = prepare_rules(&parts, &job, &ctx, spec.clone()).await;
    let config = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    parts.config =
        Arc::new(Config::from_toml_str(&config.replace("level = \"strict\"", "level = \"normal\"")).unwrap());
    let normal = prepare_rules(&parts, &job, &ctx, spec).await;
    assert_eq!(normal, strict);
}

#[tokio::test]
async fn reader_no_remove_places_cannot_overlap_hosted_bus_or_program_folders() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, job, _, _) = fixture(dir.path()).await;
    for place in [
        parts.store.home().root().join("bus-host"),
        Path::new("/usr/bin").to_owned(),
    ] {
        let task = TaskPlaces {
            worktree: Some(job.working_dir.clone()),
            task_dir: abs(&place),
            git_common_dir: None,
            git_worktree_dir: None,
            repo_checkout: None,
            agent: None,
            bus_dir: abs(&parts.store.home().root().join("bus")),
            teammate_places: Vec::new(),
            teammate_entries: Vec::new(),
        };
        let agent = AgentSandboxConfig {
            cli: job.cli,
            mode: SandboxMode::Full,
            extra_writable: Vec::new(),
            extra_readable: Vec::new(),
            account_env: BTreeMap::new(),
            signing_key: None,
        };
        let env = RunEnvironment {
            home: abs(&dir.path().join("user")),
            agents_home: parts.store.home().absolute_root().clone(),
            temp_dir: abs(&dir.path().join("temp")),
            path_dirs: Vec::new(),
            resolved_binaries: Vec::new(),
        };
        let rules = agent_core::sandbox::reader_rules_for_places(
            &task,
            &agent,
            &env,
            agent_core::sandbox::ReaderPlaces {
                programs: Vec::new(),
                readable: Vec::new(),
            },
        );
        let error = hosted_rules(&parts, &job, &task, rules).unwrap_err();
        assert!(
            matches!(error, RunError::LayDown { source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied)
        );
    }
}

#[tokio::test]
async fn reader_launch_refuses_a_program_in_codex_state_through_an_alias() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, job, ctx, mut spec) = fixture(dir.path()).await;
    let state = dir.path().join("user/codex");
    std::fs::create_dir_all(&state).unwrap();
    let program = state.join("tool");
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let alias = dir.path().join("alias");
    symlink(&program, &alias).unwrap();
    let config = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    parts.config = Arc::new(
        Config::from_toml_str(&config.replace(
            "reader_programs = [\"/usr/bin/true\"]",
            &format!("reader_programs = [\"{}\"]", alias.display()),
        ))
        .unwrap(),
    );
    let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
    let error = prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunError::ReaderWritableProgram { program: found, place } if found == program && place == state)
    );
}

#[tokio::test]
async fn reader_launch_refuses_a_path_folder_inside_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, job, ctx, mut spec) = fixture(dir.path()).await;
    let bin = job.working_dir.as_path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let config = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    parts.config = Arc::new(
        Config::from_toml_str(&config.replace(
            "agent_path = [\"/usr/bin\", \"/bin\"]",
            &format!("agent_path = [\"/usr/bin\", \"/bin\", \"{}\"]", bin.display()),
        ))
        .unwrap(),
    );
    let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
    let error = prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RunError::ReaderClosedPlace { path, closed } if path == job.working_dir.as_path() && closed == bin)
    );
}

#[tokio::test]
async fn reader_launch_lists_the_elf_loader_without_executing_library_directories() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, job, ctx, spec) = fixture(dir.path()).await;
    let text = prepare_rules(&parts, &job, &ctx, spec).await;
    let rules: serde_json::Value = serde_json::from_str(&text).unwrap();
    let bytes = std::fs::read("/usr/bin/true").unwrap();
    let loader = agent_core::sandbox::elf_interpreter(&bytes).unwrap().unwrap();
    let loader = std::fs::canonicalize(loader).unwrap();
    let executable = rules["executable"].as_array().unwrap();
    assert!(executable.contains(&serde_json::json!(loader)));
    for path in executable {
        assert!(std::fs::metadata(path.as_str().unwrap()).unwrap().is_file());
    }
}

#[tokio::test]
async fn reader_launch_refuses_a_directory_or_nonexecutable_elf_loader() {
    use std::os::unix::fs::PermissionsExt;
    for directory in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (mut parts, job, ctx, mut spec) = fixture(dir.path()).await;
        let loader = dir.path().join("loader");
        if directory {
            std::fs::create_dir(&loader).unwrap();
        } else {
            std::fs::write(&loader, "data").unwrap();
            std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let interpreter = format!("{}\0", loader.display());
        let mut bytes = vec![0_u8; 120];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
        bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
        bytes[64..68].copy_from_slice(&3_u32.to_le_bytes());
        bytes[72..80].copy_from_slice(&120_u64.to_le_bytes());
        bytes[96..104].copy_from_slice(&u64::try_from(interpreter.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(interpreter.as_bytes());
        let program = dir.path().join("program");
        std::fs::write(&program, bytes).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        parts.config = Arc::new(
            Config::from_toml_str(&config.replace(
                "reader_programs = [\"/usr/bin/true\"]",
                &format!("reader_programs = [\"{}\"]", program.display()),
            ))
            .unwrap(),
        );
        let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
        let result = prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec).await;
        assert!(
            matches!(result, Err(RunError::LayDown { path, source }) if path == loader && source.kind() == std::io::ErrorKind::InvalidInput)
        );
    }
}

#[tokio::test]
async fn reader_launch_grants_the_hosted_bus_relay_and_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, mut job, ctx, spec) = fixture(dir.path()).await;
    let relay = dir.path().join("agent-relay");
    std::fs::copy("/usr/bin/true", &relay).unwrap();
    let alias = dir.path().join("relay-alias");
    std::os::unix::fs::symlink(&relay, &alias).unwrap();
    let socket = parts
        .store
        .home()
        .absolute_root()
        .as_path()
        .join("sockets/bus-reader.sock");
    job.mcp_servers.insert(
        agent_core::cli::McpServerKind::Agentbus,
        agent_core::config::CommandLine::try_from(vec![
            alias.to_str().unwrap().to_owned(),
            "_bus-relay".to_owned(),
            socket.to_str().unwrap().to_owned(),
        ])
        .unwrap(),
    );
    let text = prepare_rules(&parts, &job, &ctx, spec).await;
    let rules: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(
        rules["executable"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(relay))
    );
    assert_eq!(rules["connectable"], serde_json::json!([socket]));
}

#[tokio::test]
async fn reader_launch_refuses_state_aliases_overlapping_worktree_and_git() {
    for relative in ["work", "work/subdir", "work/.git", "work/.git/objects", "."] {
        let dir = tempfile::tempdir().unwrap();
        let (parts, mut job, ctx, mut spec) = fixture(dir.path()).await;
        let protected = if relative == "." {
            let parent = dir.path().join("repositories");
            std::fs::create_dir(&parent).unwrap();
            let worktree = parent.join("work");
            std::fs::rename(job.working_dir.as_path(), &worktree).unwrap();
            job.working_dir = abs(&worktree);
            spec.working_dir = abs(&worktree);
            parent
        } else {
            dir.path().join(relative)
        };
        std::fs::create_dir_all(&protected).unwrap();
        let protected = std::fs::canonicalize(protected).unwrap();
        std::os::unix::fs::symlink(&protected, dir.path().join("user/codex")).unwrap();
        let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
        let result = prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec).await;
        assert!(
            matches!(result, Err(RunError::ReaderWritableProtected { path, place })
                if place == protected && (path == job.working_dir.as_path() || path == job.working_dir.as_path().join(".git"))),
            "state alias {relative} must not reopen protected storage"
        );
    }
}

#[tokio::test]
async fn reader_launch_refuses_state_aliases_overlapping_separate_git_storage() {
    for suffix in ["", "objects"] {
        let dir = tempfile::tempdir().unwrap();
        let (parts, job, ctx, mut spec) = fixture(dir.path()).await;
        let storage = dir.path().join("git-storage");
        std::fs::rename(job.working_dir.as_path().join(".git"), &storage).unwrap();
        std::fs::write(
            job.working_dir.as_path().join(".git"),
            format!("gitdir: {}\n", storage.display()),
        )
        .unwrap();
        let writable = storage.join(suffix);
        std::os::unix::fs::symlink(&writable, dir.path().join("user/codex")).unwrap();
        let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
        let result = prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec).await;
        assert!(matches!(result, Err(RunError::ReaderWritableProtected { path, place })
            if path == storage && place == std::fs::canonicalize(writable).unwrap()));
    }
}

#[tokio::test]
async fn reader_launch_refuses_a_relative_elf_interpreter() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, job, ctx, mut spec) = fixture(dir.path()).await;
    let interpreter = b"relative-loader\0";
    let mut bytes = vec![0_u8; 120];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
    bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
    bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
    bytes[64..68].copy_from_slice(&3_u32.to_le_bytes());
    bytes[72..80].copy_from_slice(&120_u64.to_le_bytes());
    bytes[96..104].copy_from_slice(&u64::try_from(interpreter.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(interpreter);
    let program = dir.path().join("program");
    std::fs::write(&program, bytes).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    parts.config = Arc::new(
        Config::from_toml_str(&config.replace(
            "reader_programs = [\"/usr/bin/true\"]",
            &format!("reader_programs = [\"{}\"]", program.display()),
        ))
        .unwrap(),
    );
    let git = crate::git::Git::new(job.working_dir.clone(), job.identity.clone());
    let result = prepare_sandbox(&parts, &job, &git, Some(&ctx), Some(kernel()), None, &mut spec).await;
    assert!(
        matches!(result, Err(RunError::LayDown { path, source }) if path == Path::new("relative-loader") && source.kind() == std::io::ErrorKind::InvalidInput)
    );
}

mod strict_program_tests;
