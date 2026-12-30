//! `agent supervise --name NAME`: runs a configured supervisor loop on `supervisor.sock`.

mod documents;
mod model;
mod run;
mod socket;
#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_core::config::{Config, SupervisorConfig, SupervisorName};
use agent_core::hostctl::HostConfig;
use agent_runtime::cgroup::{
    CgroupBaseError, SetupOutcome, daemon_cgroup_base, setup_tree_for_containment, validate_cgroup_base,
};
use agent_runtime::{control_tokens::SUPERVISORS_DIR, settings::Settings, store::Home};

use crate::commands::hostctl::{HostctlError, read_config};
use model::{RunLayout, SandboxedModelRun, SandboxedRunConfig};
use run::{HostClient, LoopError, Sources};
use socket::{LinkError, read_token};

/// Read-only entries under `AGENTS_HOME` mounted for a supervisor's model run.
const HOME_READABLE_ENTRIES: [&str; 6] = ["agents.toml", "tasks", "records", "notifications", "rules", "worktrees"];

/// The arguments of `agent supervise`.
#[derive(Debug, clap::Args)]
pub(crate) struct SuperviseArgs {
    /// The supervisor to run: its `[supervisors.NAME]` table and its token under `AGENTS_HOME/supervisors/NAME`.
    #[arg(long, value_name = "NAME")]
    name: String,
    /// The `hostctl.toml` file; its directory is the state volume, whose `work/` holds the supervisor's files and is the CLI home.
    #[arg(long, value_name = "FILE")]
    hostctl: PathBuf,
    /// Override the cgroup v2 base directory of the model runs (default: the directory of `/proc/self/cgroup` under `/sys/fs/cgroup`).
    #[arg(long, value_name = "DIR")]
    cgroup_base: Option<PathBuf>,
}
/// Why `agent supervise` could not run the supervisor.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SuperviseError {
    /// The configuration file of the home could not be read.
    #[error("cannot read the configuration of the home")]
    Config(#[source] agent_runtime::settings::SettingsError),
    /// The home has no configuration file, so it has no supervisor to run.
    #[error("the home has no configuration; add [supervisors.{0}] to agents.toml")]
    NoConfig(String),
    /// The name is not the name of a configured supervisor.
    #[error("no supervisor named {0:?} is configured in [supervisors]")]
    Unknown(String),
    /// The name is not a valid supervisor name.
    #[error("{0:?} is not a supervisor name")]
    Name(String, #[source] agent_core::ids::InvalidName),
    /// The supervisor's token could not be read.
    #[error("cannot read the supervisor's token")]
    Token(#[source] LinkError),
    /// The host configuration could not be read.
    #[error("cannot read the host configuration {0:?}")]
    Hostctl(PathBuf, #[source] Box<HostctlError>),
    /// A process path needed to launch the supervisor could not be resolved.
    #[error("cannot resolve {0}")]
    Path(&'static str, #[source] std::io::Error),
    /// The supervisor's cgroup base could not be resolved; no model run starts without a cgroup.
    #[error("cannot find the cgroup base; run with a writable /sys/fs/cgroup and PodmanArgs=--cgroupns=private")]
    CgroupBase(#[source] agent_runtime::cgroup::CgroupBaseError),
    /// The supervisor's cgroup tree could not be set up; no model run starts without a cgroup.
    #[error("cannot set up the cgroup tree; run with a writable /sys/fs/cgroup and PodmanArgs=--cgroupns=private")]
    Cgroup(#[source] agent_runtime::cgroup::SetupError),
    /// The runtime that drives the loop could not be built.
    #[error("cannot start the supervisor's runtime")]
    Runtime(#[source] std::io::Error),
    /// The loop ended with an error.
    #[error("the supervisor stopped")]
    Loop(#[source] LoopError),
}
/// Resolves the project documents of `config` from each repository's clone.
pub(crate) fn project_documents(home: &Home, config: &Config) -> Vec<documents::ProjectDocuments> {
    let projects = home
        .root()
        .parent()
        .map_or_else(|| home.root().join("projects"), |parent| parent.join("projects"));
    let mut resolved = Vec::new();
    for repo in config.repo_names() {
        let Some(configured) = config.repo(repo) else {
            continue;
        };
        if configured.supervisor_documents.is_empty() {
            continue;
        }
        resolved.push(documents::ProjectDocuments {
            repo: repo.clone(),
            clone_dir: projects.join(repo.as_str()),
            documents: configured.supervisor_documents.clone(),
        });
    }
    resolved
}

/// Runs the supervisor named in `args`, invoking its configured CLI in the full sandbox on each wake-up.
pub(crate) fn execute(home: &Home, prompts_dir: &Path, args: &SuperviseArgs) -> Result<(), SuperviseError> {
    let agent_bin = std::env::current_exe().map_err(|e| SuperviseError::Path("agent executable", e))?;
    execute_with_agent(home, prompts_dir, args, agent_bin)
}
/// Runs the supervisor named in `args` using `agent_bin` as the `sandbox-exec` wrapper executable.
pub(crate) fn execute_with_agent(
    home: &Home,
    prompts_dir: &Path,
    args: &SuperviseArgs,
    agent_bin: PathBuf,
) -> Result<(), SuperviseError> {
    let cgroup_base = match &args.cgroup_base {
        Some(base) => validate_cgroup_base(base).map(|()| base.clone()),
        None => daemon_cgroup_base(),
    };
    execute_with_agent_and_cgroup_base(home, prompts_dir, args, agent_bin, cgroup_base)
}

/// The read-only places of a supervisor's model run: the entries of [`HOME_READABLE_ENTRIES`], the prompts, each
/// configured repository clone under `projects`, and the `hostctl.toml` that `agent supervise` was started with — the
/// file alone, not the state volume around it — so that `agent hostctl --config FILE` works inside the run (#1282).
pub(crate) fn readable_mounts(
    home: &Home,
    prompts_dir: &Path,
    projects: Option<&Path>,
    config: &Config,
    hostctl_file: &Path,
) -> Vec<PathBuf> {
    let mut mounts: Vec<PathBuf> = HOME_READABLE_ENTRIES.iter().map(|e| home.root().join(e)).collect();
    mounts.push(prompts_dir.to_path_buf());
    if let Some(projects) = projects {
        mounts.extend(config.repo_names().map(|repo| projects.join(repo.as_str())));
    }
    mounts.push(hostctl_file.to_path_buf());
    mounts
}

/// Runs the supervisor named in `args` with the given cgroup base result, refusing to start when no cgroup tree can be set up.
fn execute_with_agent_and_cgroup_base(
    home: &Home,
    prompts_dir: &Path,
    args: &SuperviseArgs,
    agent_bin: PathBuf,
    cgroup_base: Result<PathBuf, CgroupBaseError>,
) -> Result<(), SuperviseError> {
    let config = Settings::load_home_config_sync(home)
        .map_err(SuperviseError::Config)?
        .ok_or_else(|| SuperviseError::NoConfig(args.name.clone()))?;
    let name: SupervisorName = args
        .name
        .parse()
        .map_err(|e| SuperviseError::Name(args.name.clone(), e))?;
    let sup = config
        .supervisors()
        .get(&name)
        .ok_or_else(|| SuperviseError::Unknown(args.name.clone()))?;
    let hostctl = read_config(&args.hostctl).map_err(|e| SuperviseError::Hostctl(args.hostctl.clone(), Box::new(e)))?;
    let work_dir = match args.hostctl.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir().map_err(|e| SuperviseError::Path("working directory", e))?,
    }
    .join("work");
    let supervisor_dir = home.root().join(SUPERVISORS_DIR).join(name.as_str());
    let projects = home.root().parent().map(|p| p.join("projects"));
    let skills_dir = projects
        .as_ref()
        .and_then(|p| config.repo_names().map(|r| p.join(r.as_str()).join("skills")).find(|s| s.is_dir()))
        .or_else(|| prompts_dir.parent().map(|p| p.join("skills")).filter(|p| p.is_dir()))
        .unwrap_or_else(|| {
            let fallback = home.root().join("skills");
            tracing::warn!(path = %fallback.display(), "the supervisor has no skills directory; skill links point to the fallback");
            fallback
        });
    let readable_mounts = readable_mounts(home, prompts_dir, projects.as_deref(), &config, &args.hostctl);
    let project_documents = project_documents(home, &config);
    let limits = config.limits().run_limits();
    let cgroup_base = cgroup_base.map_err(SuperviseError::CgroupBase)?;
    let cgroup_tree = match setup_tree_for_containment(&cgroup_base, std::process::id(), limits) {
        SetupOutcome::Applied(tree) => Some(Arc::new(tree)),
        SetupOutcome::NotApplied(error) => return Err(SuperviseError::Cgroup(error)),
    };
    let inv = &sup.investigator;
    let account_env = inv
        .account
        .as_ref()
        .and_then(|a| config.accounts().get(a))
        .map(|a| {
            a.env()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let runner = Arc::new(
        SandboxedModelRun::new(SandboxedRunConfig {
            name: name.clone(),
            cli: inv.cli,
            program: config.binaries().program(inv.cli).clone(),
            model: inv.model.clone(),
            extra_args: inv.args.clone(),
            context: inv.context,
            output: inv.output,
            account_env,
            layout: RunLayout {
                work_dir,
                skills_dir,
                documents_dir: home.root().join("supervision/documents"),
                supervisor_documents: sup.documents.clone(),
                project_documents,
            },
            agents_home: home.root().to_path_buf(),
            supervisor_dir: supervisor_dir.clone(),
            prompts_dir: prompts_dir.to_path_buf(),
            readable_mounts,
            connectable_sockets: vec![home.supervisor_socket_dir(), hostctl.socket().to_path_buf()],
            agent_bin,
            run_timeout: sup.run_minutes.as_duration(),
        })
        .with_cgroup_tree(cgroup_tree),
    );
    run_loop(home, &hostctl, &name, sup, &supervisor_dir, runner)
}

/// Runs the supervisor's event loop on a new runtime, with the host client and the configured revive permission.
fn run_loop(
    home: &Home,
    hostctl: &HostConfig,
    name: &SupervisorName,
    sup: &SupervisorConfig,
    supervisor_dir: &Path,
    runner: Arc<SandboxedModelRun>,
) -> Result<(), SuperviseError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(SuperviseError::Runtime)?;
    rt.block_on(async {
        let sources = Sources {
            socket: home.supervisor_socket_file(),
            token: read_token(supervisor_dir).await.map_err(SuperviseError::Token)?,
            token_dir: Some(supervisor_dir.to_path_buf()),
            notifications: home.notifications_dir(),
        };
        let host = Arc::new(
            HostClient::new(
                hostctl.socket().to_path_buf(),
                hostctl.wait_minutes(),
                name.as_str().to_owned(),
            )
            .credential_directory(supervisor_dir.to_path_buf()),
        );
        let revive = sup.revive;
        run::supervise_with_host(
            sources,
            sup.wake_limits(),
            Some(sup.stall_after()),
            runner,
            host,
            revive,
        )
        .await
        .map_err(SuperviseError::Loop)
    })
}
