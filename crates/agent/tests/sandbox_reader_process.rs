//! Kernel enforcement of the independent reader grants, without a model CLI.
use agent_core::config::{AbsolutePath, SandboxMode};
use agent_core::kinds::CliKind;
use agent_core::sandbox::{AgentSandboxConfig, ReaderPlaces, RunEnvironment, TaskPlaces, reader_rules_for_places};
use agent_runtime::sandbox::{KernelSupport, SANDBOX_UNAVAILABLE_EXIT, probe_kernel};
use std::{
    collections::BTreeMap,
    fs, io,
    path::PathBuf,
    process::{Command, Output},
};

/// Dynamic interpreter on the supported Linux image.
const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
/// Isolated reader places and the serialized production builder output.
struct World {
    /// Retains every temporary place until the child exits.
    _dir: tempfile::TempDir,
    /// Read-only checkout.
    worktree: PathBuf,
    /// Writable place without removal.
    task: PathBuf,
    /// Unreadable program folder.
    closed: PathBuf,
    /// Rules consumed by the sandbox wrapper.
    rules: PathBuf,
}
fn abs(path: &std::path::Path) -> io::Result<AbsolutePath> {
    path.to_str()
        .ok_or_else(|| io::Error::other("non-UTF-8 fixture path"))?
        .parse()
        .map_err(io::Error::other)
}
impl World {
    fn new() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let worktree = dir.path().join("checkout");
        let task = dir.path().join("task");
        let closed = dir.path().join("programs");
        let state = dir.path().join("codex-state");
        for path in [&worktree, &task, &closed, &state] {
            fs::create_dir(path)?;
        }
        fs::write(worktree.join("file"), "original")?;
        fs::write(task.join("file"), "original")?;
        fs::copy("/bin/true", worktree.join("unlisted"))?;
        fs::copy("/bin/true", closed.join("unlisted"))?;
        let places = TaskPlaces {
            worktree: Some(abs(&worktree)?),
            task_dir: abs(&task)?,
            git_common_dir: None,
            git_worktree_dir: None,
            repo_checkout: None,
            agent: None,
            bus_dir: abs(&dir.path().join("bus"))?,
            teammate_places: Vec::new(),
            teammate_entries: Vec::new(),
        };
        let env = RunEnvironment {
            home: abs(dir.path())?,
            agents_home: abs(&dir.path().join("agents"))?,
            temp_dir: abs(&task.join("tmp"))?,
            path_dirs: vec![abs(std::path::Path::new("/usr/bin"))?],
            resolved_binaries: Vec::new(),
        };
        let agent = AgentSandboxConfig {
            cli: CliKind::Codex,
            mode: SandboxMode::Full,
            extra_writable: Vec::new(),
            extra_readable: Vec::new(),
            account_env: BTreeMap::from([(
                "CODEX_HOME".parse().map_err(io::Error::other)?,
                state
                    .into_os_string()
                    .into_string()
                    .map_err(|value| io::Error::other(format!("non-UTF-8 state {}", value.display())))?,
            )]),
            signing_key: None,
        };
        let programs = ["/bin/sh", "/bin/rm", LOADER]
            .into_iter()
            .map(|name| fs::canonicalize(name).and_then(|path| abs(&path)))
            .collect::<io::Result<Vec<_>>>()?;
        let readable = ["/lib/x86_64-linux-gnu", "/etc/ld.so.cache"]
            .into_iter()
            .map(|name| fs::canonicalize(name).and_then(|path| abs(&path)))
            .collect::<io::Result<Vec<_>>>()?;
        let rules = dir.path().join("rules.json");
        fs::write(
            &rules,
            serde_json::to_vec(&reader_rules_for_places(
                &places,
                &agent,
                &env,
                ReaderPlaces { programs, readable },
            ))
            .map_err(io::Error::other)?,
        )?;
        Ok(Self {
            _dir: dir,
            worktree,
            task,
            closed,
            rules,
        })
    }
    fn run(&self, script: &str, path: &std::path::Path) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["sandbox-exec", "--rules"])
            .arg(&self.rules)
            .args(["--", "/bin/sh", "-c", script, "sh"])
            .arg(path)
            .output()
    }
}
fn assert_status(output: &Output, expected: i32) -> bool {
    let supported = match probe_kernel() {
        KernelSupport::Landlock(caps) => caps.fs_write && caps.fs_read,
        KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => false,
    };
    assert_eq!(
        output.status.code(),
        Some(if supported {
            expected
        } else {
            i32::from(SANDBOX_UNAVAILABLE_EXIT)
        }),
        "{output:?}"
    );
    supported
}
#[test]
fn an_unlisted_program_is_refused_by_execve() {
    let world = World::new().expect("reader places");
    let output = world.run("exec \"$1/unlisted\"", &world.worktree).expect("wrapper");
    assert_status(&output, 126);
}
#[test]
fn the_loader_cannot_read_an_unlisted_program_in_a_closed_folder() {
    let world = World::new().expect("reader places");
    let output = world
        .run(&format!("exec {LOADER} \"$1/unlisted\""), &world.closed)
        .expect("wrapper");
    assert_status(&output, 127);
}
#[test]
fn the_reader_worktree_is_read_only() {
    let world = World::new().expect("reader places");
    let output = world
        .run("printf changed > \"$1/file\"", &world.worktree)
        .expect("wrapper");
    assert_status(&output, 2);
    assert_eq!(fs::read(world.worktree.join("file")).unwrap(), b"original");
}
#[test]
fn a_reader_cannot_remove_a_file_in_its_task_folder() {
    let world = World::new().expect("reader places");
    let output = world
        .run("printf created > \"$1/new\" && exec /bin/rm \"$1/file\"", &world.task)
        .expect("wrapper");
    if assert_status(&output, 1) {
        assert_eq!(fs::read(world.task.join("new")).unwrap(), b"created");
    }
    assert_eq!(fs::read(world.task.join("file")).unwrap(), b"original");
}
#[test]
fn an_allowed_loader_can_load_readable_code() {
    let world = World::new().expect("reader places");
    let output = world
        .run(&format!("exec {LOADER} \"$1/unlisted\""), &world.worktree)
        .expect("wrapper");
    assert_status(&output, 0);
}
