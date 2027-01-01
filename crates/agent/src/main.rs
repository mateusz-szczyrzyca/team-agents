//! The `agent` command: starts and steers AI coding agents on this host (see `docs/architecture.md`).
//!
//! `agent daemon` runs the daemon; every other command is a client of its socket (`agent status`). The other commands
//! arrive with the later items of the plan.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use agent_core::config::CheckName;
use agent_core::ids::{AgentName, InvalidId, RoundId, TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::protocol::{HistoryView, SayError, Target, ViewZone};
use agent_core::state::MergeMode;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

mod bus_identity;
mod client;
// Test code lives under `tests/`: the builders of states, the stand-in for the daemon's socket and the tests of the
// command line. The modules keep their names, so `crate::fixtures` is still `crate::fixtures`.
#[cfg(test)]
#[path = "../tests/support/recorded_worktree.rs"]
mod recorded_worktree;

#[cfg(test)]
#[path = "tests/commands.rs"]
mod command_tests;
mod commands;
mod control_tokens;
mod daemon;
#[cfg(test)]
#[path = "tests/debug_command.rs"]
mod debug_command_tests;
#[cfg(test)]
#[path = "tests/delegation_check.rs"]
mod delegation_check_tests;
mod environment;
#[cfg(test)]
#[path = "tests/fixtures.rs"]
mod fixtures;
#[cfg(test)]
#[path = "tests/gate_command.rs"]
mod gate_command_tests;
mod lines;
#[cfg(test)]
#[path = "tests/log_calls.rs"]
mod log_calls_tests;
#[cfg(test)]
#[path = "tests/log_command.rs"]
mod log_command_tests;
#[cfg(test)]
#[path = "tests/log_task_prompts.rs"]
mod log_task_prompts_tests;
#[cfg(test)]
#[path = "tests/requests_source.rs"]
mod requests_source_tests;
#[cfg(test)]
#[path = "tests/voting_commands.rs"]
mod voting_command_tests;

#[cfg(test)]
#[path = "tests/room_commands.rs"]
mod room_command_tests;
#[cfg(test)]
#[path = "tests/run_command.rs"]
mod run_command_tests;
mod split_context;
#[cfg(test)]
#[path = "tests/status_devices.rs"]
mod status_devices_tests;
#[cfg(test)]
#[path = "tests/status_json.rs"]
mod status_json_tests;
#[cfg(test)]
#[path = "tests/status_short.rs"]
mod status_short_tests;
#[cfg(test)]
#[path = "tests/steer_commands.rs"]
mod steer_command_tests;
mod supervise;
#[cfg(test)]
#[path = "tests/testing.rs"]
mod testing;
mod versions;

use crate::client::{ClientError, Connection};
use crate::commands::accept::accept;
use crate::commands::add::add;
use crate::commands::answer::{AnswerError, Source, answer};
use crate::commands::board_done_check::{self, BoardDoneCheckArgs, BoardDoneCheckError, Caller};
use crate::commands::hostctl::{self, HostctlVerb};
use crate::commands::restart_check;
use crate::commands::unhold::unhold;

use crate::commands::bus_relay::{self, BusRelayArgs};
use crate::commands::control::ControlError;
use crate::commands::daemon::{DaemonCommandError, daemon};
use crate::commands::debug::{DebugCliArgs, DebugError, debug};
use crate::commands::delegation_check::{self, DelegationCheckArgs};
use crate::commands::gate::{GateError, gate, task_in};
use crate::commands::guard::{GuardCommitError, guard_commit};
use crate::commands::log::{LogError, LogRequest, log_in};
use crate::commands::pause::pause;
use crate::commands::remove::remove;
use crate::commands::renew::renew;
use crate::commands::resource::{ResourceRunError, resource_run};
use crate::commands::resume::resume;
use crate::commands::run::{RunError, RunInput, prepare, start};
use crate::commands::sandbox_exec::{self, SandboxExecArgs, SandboxExecError};
use crate::commands::say::{say, text as say_text};
use crate::commands::status::requests::Source as RequestsSource;
use crate::commands::status::{
    Activity, Detail, DeviceForm, StatusError, status_accounts, status_devices, status_investigators, status_json,
    status_running_shown, status_shown,
};
use crate::commands::stop::stop;
use crate::commands::swap::swap;
use crate::commands::unpause::unpause;
use crate::environment::{EditorError, Environment, EnvironmentError, RunEnvironment};
use agent_runtime::agentbus::AgentBus;
use agent_runtime::process::error_chain;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;

/// Exit status of a command line that clap refuses: its own convention for usage errors.
const USAGE_ERROR: u8 = 2;

/// The command line of `agent`.
#[derive(Debug, Parser)]
#[command(name = "agent", version, about = "Starts and steers AI coding agents on this host")]
struct Cli {
    /// What to do; without one the help is shown.
    #[command(subcommand)]
    command: Option<Command>,
}

/// The commands of `agent`.
#[derive(Debug, Subcommand)]
enum Command {
    /// Runs the daemon: the owner of the state and of every model run, which the other commands talk to.
    Daemon(DaemonArgs),
    /// Shows the crate versions, the teams the daemon knows, their rounds, their live tasks with what each does and a count of their tasks (--task adds every task, the plans and the parts).
    Status(StatusArgs),
}

/// The name of the command that starts a task or a team.
const RUN: &str = "run";

/// The name of the command that runs the repository's gate.
const GATE: &str = "gate";

/// The name of the command that runs a command with a shared device.
const RESOURCE: &str = "resource";

/// What `agent resource` does, in short, for `agent --help`.
const RESOURCE_ABOUT: &str = "Runs a command with a shared device, one task at a time, under the lock of the daemon";

/// What `agent gate` is for, as the help says.
const GATE_ABOUT: &str =
    "Runs the repository's gate for a task, one gate at a time on the machine, and says what it said";

/// The name of the command that the `commit-msg` hook of an agent's runs calls.
const GUARD_COMMIT: &str = "guard-commit";

/// What `agent guard-commit` is for, as the help says; the command is hidden from the list of commands.
const GUARD_COMMIT_ABOUT: &str = "Asked by the commit-msg hook of an agent's runs: refuses a commit that changes a test a RED: commit froze, unless it is a TEST-FIX: commit";

/// The name of the command that tells the story of a round or a team from the history.
const LOG: &str = "log";

/// The name of the command that lists the checkpoints of a round or a task.
const CHECKPOINTS: &str = "checkpoints";

/// What `agent checkpoints` is for, as the help says.
const CHECKPOINTS_ABOUT: &str = "Reads history directly, with no daemon needed. Lists the checkpoints of a round or a task, oldest first, one line each; --show [N] prints checkpoint N (the last by default) as an agent is told it; --json prints the records as JSON lines";

/// The name of the hidden command the bus runs to check a request to a worker against the requester's plan.
const DELEGATION_CHECK: &str = "_delegation-check";

/// What `agent _delegation-check` is for, as the help says; the command is hidden from the list of commands.
const DELEGATION_CHECK_ABOUT: &str =
    "Asked by agentbus delegate: judges a request to a worker against the requester's plan";

/// The name of the hidden command the bus runs to ask whether a task's result may be submitted.
const BOARD_DONE_CHECK: &str = "_board_done_check";

/// What `agent _board_done_check` is for, as the help says; the command is hidden from the list of commands.
const BOARD_DONE_CHECK_ABOUT: &str =
    "Asked by agentbus board_done: says whether a gate passed at the last commit of the task's worktree";

/// The name of the command that says what a restart of the daemon would cut now.
const RESTART_CHECK: &str = "restart-check";

/// What `agent restart-check` is for, as the help says.
const RESTART_CHECK_ABOUT: &str = "Lists what a restart of the daemon would cut now: runs, pool workers, gates and merges the harness owes; exits 0 when nothing";

/// The name of the command that runs the host side of the supervisor: `agent hostctl <verb>`.
const HOSTCTL: &str = "hostctl";

/// The name of the command that runs a configured supervisor: `agent supervise --name NAME`.
const SUPERVISE: &str = "supervise";

/// What `agent supervise` is for, as the help says.
const SUPERVISE_ABOUT: &str =
    "Run a configured supervisor: it wakes on questions, notices, merges, stalls, a silent daemon and every hour.";

/// What `agent hostctl` is for, as the help says.
const HOSTCTL_ABOUT: &str = "Runs on the host, not in a sandbox: the verbs that ask the daemon and restart it, with the configuration the human writes";

/// Hidden stdio relay command for a daemon-owned bus socket.
const BUS_RELAY: &str = "_bus-relay";

/// Hidden exact-argument Git capability query for the hosted bus.
const BUS_HEAD: &str = "rev-parse";

/// The name of the hidden command that enforces a `sandbox-rules.json` file and `exec`s a program.
const SANDBOX_EXEC: &str = "sandbox-exec";

/// What `agent sandbox-exec` is for, as the help says; the command is hidden from the list of commands.
const SANDBOX_EXEC_ABOUT: &str = "Applies a sandbox rules file and replaces this process with a program";

/// What `agent log` is for, as the help says.
const LOG_ABOUT: &str = "Reads history directly, with no daemon needed; a supervisor without a history.db is served by the daemon. With --reminders [--days N]: a table of the reminders of the last N days (7 by default), agent by agent. With --models [--days N]: four model-profile tables for the last N days (7 by default), or one JSON object per agent and role with --json. With only --round or --team and optional --prompts, --no-steps, --full, --json: tells the story. With no scope, both scopes, --show log, or any row filter: prints daemon log rows. Row filters are --task, --run, --agent, --level, --event, --since, --until, --grep, -n and -f. With --calls: prints the outside calls of the daemon (git, agentbus, GitHub), taking --task, --run, --since, --until, -n, -f, --utc and --json.";

/// The name of the command that diagnoses a team, round or task into a directory.
const DEBUG: &str = "debug";

/// What `agent debug` is for, as the help says.
const DEBUG_ABOUT: &str = "Diagnoses a team, round or task into a directory with a summary that names what is wrong";

/// What `agent run` is for, as the help says.
const RUN_ABOUT: &str = "Starts a task or a team on the repository the current directory is in";

/// What a command line says: one of the commands of [`Cli`], or `run`.
///
/// `run` (and `gate`, in [`Invocation`]) is added to the command line when it is parsed ([`parse`]) and is not a variant of [`Command`]: the tests of the
/// command line match that enum exhaustively, so a new command is kept out of it until they are changed.
#[derive(Debug)]
enum Parsed {
    /// `daemon`, `status` or no command.
    Cli(Cli),
    /// `run`.
    Run(RunArgs),
}

/// Parses `args` (the program name first) as `agent` takes them.
///
/// # Errors
/// [`clap::Error`] for a command line that is wrong, and for `--help` and `--version`, which clap shows as errors.
fn parse<I, T>(args: I) -> Result<Parsed, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut matches = command().try_get_matches_from(args)?;
    if matches.subcommand_name() == Some(RUN)
        && let Some((_, run)) = matches.remove_subcommand()
    {
        return Ok(Parsed::Run(RunArgs::from_arg_matches(&run)?));
    }
    Ok(Parsed::Cli(Cli::from_arg_matches(&matches)?))
}

/// The command line of `agent`: the commands of [`Cli`], `run` and `gate`; the parser and the help are made from it.
fn command() -> clap::Command {
    // The description is set after the arguments: `augment_args` gives the command the doc comment of `RunArgs`.
    let with_run = Cli::command()
        .subcommand(RunArgs::augment_args(clap::Command::new(RUN)).about(RUN_ABOUT))
        .subcommand(GateArgs::augment_args(clap::Command::new(GATE)).about(GATE_ABOUT))
        .subcommand(Resource::augment_subcommands(
            clap::Command::new(RESOURCE)
                .subcommand_required(true)
                .about(RESOURCE_ABOUT),
        ))
        .subcommand(
            GuardCommitArgs::augment_args(clap::Command::new(GUARD_COMMIT))
                .about(GUARD_COMMIT_ABOUT)
                .hide(true),
        )
        .subcommand(
            DelegationCheckArgs::augment_args(clap::Command::new(DELEGATION_CHECK))
                .about(DELEGATION_CHECK_ABOUT)
                .hide(true),
        )
        .subcommand(
            BoardDoneCheckArgs::augment_args(clap::Command::new(BOARD_DONE_CHECK))
                .about(BOARD_DONE_CHECK_ABOUT)
                .hide(true),
        )
        .subcommand(clap::Command::new(RESTART_CHECK).about(RESTART_CHECK_ABOUT))
        .subcommand(BusRelayArgs::augment_args(clap::Command::new(BUS_RELAY)).hide(true))
        .subcommand(bus_identity::HeadArgs::augment_args(clap::Command::new(BUS_HEAD)).hide(true))
        .subcommand(
            SandboxExecArgs::augment_args(clap::Command::new(SANDBOX_EXEC))
                .about(SANDBOX_EXEC_ABOUT)
                .hide(true),
        )
        .subcommand(HostctlVerb::augment_subcommands(
            clap::Command::new(HOSTCTL)
                .subcommand_required(true)
                .about(HOSTCTL_ABOUT),
        ))
        .subcommand(supervise::SuperviseArgs::augment_args(
            clap::Command::new(SUPERVISE).about(SUPERVISE_ABOUT),
        ))
        .subcommand(LogArgs::augment_args(clap::Command::new(LOG)).about(LOG_ABOUT))
        .subcommand(CheckpointsArgs::augment_args(clap::Command::new(CHECKPOINTS)).about(CHECKPOINTS_ABOUT))
        .subcommand(DebugArgs::augment_args(clap::Command::new(DEBUG)).about(DEBUG_ABOUT));
    // `augment_subcommands` gives the command the doc comment of `Steer` as its description: the description is kept.
    let about = with_run.get_about().cloned();
    let steering = Steer::augment_subcommands(with_run);
    match about {
        Some(about) => steering.about(about),
        None => steering,
    }
}

/// What a command line says, with the commands that steer: [`Parsed`] and [`Steer`].
///
/// [`Steer`] is kept out of [`Parsed`] and [`Command`] for the reason `run` is: the tests of the command line match
/// those enums exhaustively.
#[derive(Debug)]
enum Invocation {
    /// `daemon`, `status`, `run` or no command.
    Parsed(Parsed),
    /// `answer`, `stop`, `pause`, `unpause`, `resume` or `say`.
    Steer(Steer),
    /// `gate`.
    Gate(GateArgs),
    /// `resource`.
    Resource(Resource),
    /// `guard-commit`.
    GuardCommit(GuardCommitArgs),
    /// `log`.
    Log(LogArgs),
    /// `checkpoints`.
    Checkpoints(CheckpointsArgs),
    /// `debug`.
    Debug(DebugArgs),
    /// `_delegation-check`.
    DelegationCheck(DelegationCheckArgs),
    /// `_board_done_check`.
    BoardDoneCheck(BoardDoneCheckArgs),
    /// `restart-check`: what a restart of the daemon would cut now.
    RestartCheck,
    /// `hostctl`: a verb of the host side of the supervisor.
    Hostctl(HostctlVerb),
    /// `supervise`: runs a configured supervisor.
    Supervise(supervise::SuperviseArgs),
    /// `sandbox-exec`.
    SandboxExec(SandboxExecArgs),
    /// `_bus-relay`.
    BusRelay(BusRelayArgs),
    /// Restricted hosted-bus Git query.
    BusHead(bus_identity::HeadArgs),
}

/// Parses `args` (the program name first) as `agent` takes them, the commands that steer included.
///
/// # Errors
/// [`clap::Error`] as for [`parse`].
fn parse_invocation<I, T>(args: I) -> Result<Invocation, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let matches = command().try_get_matches_from(&args)?;
    if matches.subcommand_name().is_some_and(Steer::has_subcommand) {
        return Ok(Invocation::Steer(Steer::from_arg_matches(&matches)?));
    }
    // `gate` is added to the command line like `run`, so the matches are read here, where it is taken out of them.
    if let Some((GATE, gate)) = matches.subcommand() {
        return Ok(Invocation::Gate(GateArgs::from_arg_matches(gate)?));
    }
    if let Some((RESOURCE, resource)) = matches.subcommand() {
        return Ok(Invocation::Resource(Resource::from_arg_matches(resource)?));
    }
    if let Some((GUARD_COMMIT, guard)) = matches.subcommand() {
        return Ok(Invocation::GuardCommit(GuardCommitArgs::from_arg_matches(guard)?));
    }
    if let Some((LOG, log)) = matches.subcommand() {
        return Ok(Invocation::Log(LogArgs::from_arg_matches(log)?));
    }
    if let Some((CHECKPOINTS, checkpoints)) = matches.subcommand() {
        return Ok(Invocation::Checkpoints(CheckpointsArgs::from_arg_matches(checkpoints)?));
    }
    if let Some((DELEGATION_CHECK, check)) = matches.subcommand() {
        return Ok(Invocation::DelegationCheck(DelegationCheckArgs::from_arg_matches(
            check,
        )?));
    }
    if let Some((BOARD_DONE_CHECK, check)) = matches.subcommand() {
        return Ok(Invocation::BoardDoneCheck(BoardDoneCheckArgs::from_arg_matches(check)?));
    }
    if matches.subcommand_name() == Some(RESTART_CHECK) {
        return Ok(Invocation::RestartCheck);
    }
    if let Some((HOSTCTL, hostctl)) = matches.subcommand() {
        return Ok(Invocation::Hostctl(HostctlVerb::from_arg_matches(hostctl)?));
    }
    if let Some((SUPERVISE, supervise)) = matches.subcommand() {
        return Ok(Invocation::Supervise(supervise::SuperviseArgs::from_arg_matches(
            supervise,
        )?));
    }
    if let Some((BUS_HEAD, head)) = matches.subcommand() {
        return Ok(Invocation::BusHead(bus_identity::HeadArgs::from_arg_matches(head)?));
    }
    if let Some((BUS_RELAY, relay)) = matches.subcommand() {
        return Ok(Invocation::BusRelay(BusRelayArgs::from_arg_matches(relay)?));
    }
    if let Some((SANDBOX_EXEC, sandbox)) = matches.subcommand() {
        return Ok(Invocation::SandboxExec(SandboxExecArgs::from_arg_matches(sandbox)?));
    }
    if let Some((DEBUG, debug)) = matches.subcommand() {
        return Ok(Invocation::Debug(DebugArgs::from_arg_matches(debug)?));
    }
    parse(args).map(Invocation::Parsed)
}

/// The arguments of `agent run`.
#[derive(Debug, Args)]
struct RunArgs {
    /// The agents to run, then the task unless it is in a file: one agent is a task of its own, more are a team.
    #[arg(required_unless_present = "check", value_name = "AGENTS... TASK")]
    words: Vec<String>,
    /// The file with the task list, instead of the last argument.
    #[arg(short = 'f', long = "file", value_name = "FILE")]
    file: Option<PathBuf>,
    /// Check the task list file and exit without starting a team or talking to the daemon.
    #[arg(
        long,
        requires = "file",
        conflicts_with_all = ["words", "coordinator", "short_desc", "no_merge", "allow_unpushed_base"]
    )]
    check: bool,
    /// The agent that coordinates the team; it wins over the `Coordinator:` line of the task list.
    #[arg(long, value_name = "NAME")]
    coordinator: Option<AgentName>,
    /// A line of at most 70 characters that says what the task is, for a task given as text (a file has its own
    /// `Short desc:` line).
    #[arg(long, value_name = "TEXT")]
    short_desc: Option<String>,
    /// Stop before the merge of an approved pull request and hand it to you.
    #[arg(long)]
    no_merge: bool,
    /// Permit unpublished commits on the base branch.
    #[arg(long)]
    allow_unpushed_base: bool,
}

/// The arguments of `agent guard-commit`.
#[derive(Debug, Args)]
struct GuardCommitArgs {
    /// The file that holds the message of the commit, which git gives its `commit-msg` hook.
    message_file: PathBuf,
    /// The directory of the run whose hook asks: where the refusal of a merge leaves its note for the daemon. No
    /// value for a direct call of the command or a hook of an older run, which has no run to note a refusal in.
    #[arg(long, value_name = "DIR")]
    run_dir: Option<PathBuf>,
}

/// The arguments of `agent checkpoints`.
#[derive(Debug, Args)]
struct CheckpointsArgs {
    /// The round (`round-…`) or the task (`task-…`) whose checkpoints to list.
    #[arg(value_parser = parse_checkpoints_target, value_name = "TARGET")]
    target: commands::checkpoints::Target,
    /// Print checkpoint N (1 is the oldest; without N, the last) as an agent is told it, not the listing.
    #[arg(long, value_name = "N", num_args = 0..=1, conflicts_with = "json")]
    #[expect(
        clippy::option_option,
        reason = "clap's optional value of an optional flag: absent, present without N, present with N"
    )]
    show: Option<Option<std::num::NonZeroUsize>>,
    /// Print the checkpoints as JSON lines, as `agent log --json` prints its records.
    #[arg(long)]
    json: bool,
}

/// Reads a `round-…` or `task-…` word of the command line.
fn parse_checkpoints_target(text: &str) -> Result<commands::checkpoints::Target, commands::checkpoints::InvalidTarget> {
    text.parse()
}

/// The arguments of `agent log`.
#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("what").multiple(true).args(["round", "team", "task"]))]
// Each bool is one switch of the command line; the switches are not one state that an enum could carry.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is one switch of `agent log`: --prompts, --no-steps, --json, --utc, --reminders, --models"
)]
#[command(group = clap::ArgGroup::new("counts").multiple(true).args(["reminders", "models"]))]
struct LogArgs {
    /// Predicates that select daemon log rows instead of a story.
    #[command(flatten)]
    rows: commands::log::rows::RowArgs,
    /// The round to tell (`round-…`): its item, its agents, every run, the pull request and the reviews, to its end.
    #[arg(long, value_parser = parse_round, value_name = "ROUND")]
    round: Option<RoundId>,
    /// The team to tell (`team-…`): the stories of its rounds, in order.
    #[arg(long, value_parser = parse_team, value_name = "TEAM")]
    team: Option<TeamId>,
    /// Print every prompt whole: in a story instead of its first lines; in the rows, after the start of each run.
    #[arg(long)]
    prompts: bool,
    /// Leave the steps of the runs out of the text, also out of the rows of a scope.
    #[arg(long)]
    no_steps: bool,
    /// Print the steps and their results with no cut at all, the messages of the agent whole too; without it a message
    /// is its first line and a command is cut only above 2000 characters, with the number left out.
    #[arg(long, conflicts_with = "no_steps")]
    full: bool,
    /// Print the records as JSON lines, each exactly once, whole: `--prompts` and `--no-steps` do not change them.
    #[arg(long)]
    json: bool,
    /// Print the times in UTC as the files hold them (RFC 3339, `Z`), not in the zone of this machine.
    #[arg(long)]
    utc: bool,
    /// Count the reminders of the harness agent by agent instead of telling a story: the reminders to commit, the
    /// context reminders, how many of the commit reminders were followed and after how many minutes (the median), and
    /// how many runs were cut. Takes no scope, row filter or format; `--days` says how far back.
    #[arg(long)]
    reminders: bool,
    /// Print delivery, time, tokens and problems per model and role.
    #[arg(long, conflicts_with_all = ["round", "team", "task", "run", "agent", "level", "event", "supervisor", "since", "until", "limit", "follow", "grep", "stats", "show", "reminders", "calls", "prompts", "no_steps", "full"])]
    models: bool,
    /// With `--reminders` or `--models`: how many days back to count.
    #[arg(long, requires = "counts", default_value_t = 7, value_name = "DAYS")]
    days: u32,
    /// Print the outside calls of the daemon (git, agentbus, GitHub) instead: one line each, oldest first, with its
    /// time, tool, operation, task, code, outcome, duration and arguments; a failed call adds the first line of its
    /// stderr. Takes the row filters `--task`, `--run`, `--since`, `--until`, `-n`, `-f`, `--utc` and `--json`.
    #[arg(
        long,
        conflicts_with_all = [
            "round", "team", "show", "grep", "level", "event", "supervisor", "reminders", "agent", "stats", "prompts", "no_steps", "full"
        ]
    )]
    calls: bool,
}

/// Why a text is not a round.
#[derive(Debug, thiserror::Error)]
#[error("{text:?} is not a round ID (round-YYYYMMDD-HHMMSS-xxxx)")]
struct RoundArgError {
    /// What was given.
    text: String,
    /// What is wrong with it.
    #[source]
    source: InvalidId,
}

/// Reads a round ID from the command line.
fn parse_round(text: &str) -> Result<RoundId, RoundArgError> {
    text.parse().map_err(|source| RoundArgError {
        text: text.to_owned(),
        source,
    })
}

/// Why a text is not a team.
#[derive(Debug, thiserror::Error)]
#[error("{text:?} is not a team ID (team-YYYYMMDD-HHMMSS-xxxx)")]
struct TeamArgError {
    /// What was given.
    text: String,
    /// What is wrong with it.
    #[source]
    source: InvalidId,
}

/// Reads a team ID from the command line.
fn parse_team(text: &str) -> Result<TeamId, TeamArgError> {
    text.parse().map_err(|source| TeamArgError {
        text: text.to_owned(),
        source,
    })
}

/// `agent resource` subcommands.
#[derive(Debug, Subcommand)]
enum Resource {
    /// Runs a command with a shared device under the daemon's lock.
    Run(ResourceRunArgs),
}

/// Arguments of `agent resource run`.
#[derive(Debug, Args)]
struct ResourceRunArgs {
    /// Declared `[resources.NAME]` to lock.
    #[arg(value_parser = |s: &str| s.parse::<CheckName>().map_err(|e| e.to_string()))]
    name: CheckName,
    /// Command and arguments after `--`.
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND [ARGS...]"
    )]
    command: Vec<String>,
}

/// The arguments of `agent gate`.
#[derive(Debug, Args)]
struct GateArgs {
    /// The task whose worktree the gate runs in (`task-…`); the task of the worktree the command runs in without one.
    #[arg(value_parser = parse_task)]
    task: Option<TaskId>,
}

/// The commands that steer a task or a team, and answer the questions of a task.
#[derive(Debug, Subcommand)]
enum Steer {
    /// Records a blind vote; a human vote decides immediately.
    Vote(commands::proposals::VoteArgs),
    /// Lists proposals with only the votes the authenticated reader may see.
    Proposals,
    /// Answers the questions of a task, in your editor or from a file; the task goes on with the answers.
    Answer(AnswerArgs),
    /// Stops a task or a team: its run ends and nothing of it starts until it is resumed.
    Stop(TargetArgs),
    /// Pauses a task or a team: its run ends and nothing of it starts until it is unpaused.
    Pause(TargetArgs),
    /// Lets a paused task or team go on, in the session it was in.
    Unpause(TargetArgs),
    /// Starts a stopped, failed or waiting task or team again.
    Resume(TargetArgs),
    /// Says something to a task or a team, through the bus: they read it when they next look at their messages.
    Say(SayArgs),
    /// Reads the supervisors' shared room, posts a reply or passes a turn.
    Room(commands::room::RoomArgs),
    /// Sends the human a notification through the daemon: for a supervisor with the `notify` permission, about what
    /// needs the human's decision.
    Notify(NotifyArgs),
    /// Starts the next run of a task as a new session, briefed from its checkpoint, its commits and its unread messages.
    Renew(RenewArgs),
    /// Changes the agent holding a task.
    Swap(SwapArgs),
    /// Adds a free agent to the team that owns an open round.
    Add(AddArgs),
    /// Takes a team out of the daemon: its unmerged branches are bundled, its open pull requests closed, and its worktrees and branches deleted. `--force` ends its runs first.
    Remove(RemoveArgs),
    /// Accepts a team whose closing checks are accepting and closes it as done.
    Accept(AcceptArgs),
    /// Lifts the hold a provider put on an agent, or on every agent of an account, once its limit is raised: the agents take new runs again at once.
    Unhold(UnholdArgs),
}

/// The arguments of `agent add`.
#[derive(Debug, Args)]
struct AddArgs {
    /// The open round whose team gets the agent (`round-…`).
    #[arg(value_parser = parse_round)]
    round: RoundId,
    /// The agent to add to the team.
    agent: AgentName,
}

/// The arguments of `agent swap`.
#[derive(Debug, Args)]
struct SwapArgs {
    /// The task to swap (`task-…`).
    #[arg(value_parser = parse_task)]
    task: TaskId,
    /// The agent to give the task to.
    agent: AgentName,
}

/// The arguments of `agent remove`.
#[derive(Debug, Args)]
struct RemoveArgs {
    /// The team to remove (`team-…`).
    #[arg(value_parser = parse_team)]
    team: TeamId,
    /// End the runs going in the team first, instead of refusing while one goes.
    #[arg(long)]
    force: bool,
}

/// The arguments of `agent accept`.
#[derive(Debug, Args)]
struct AcceptArgs {
    /// The accepting team to close (`team-…`).
    #[arg(value_parser = parse_team)]
    team: TeamId,
}

/// The arguments of `agent unhold`.
#[derive(Debug, Args)]
struct UnholdArgs {
    /// An agent or investigator, or an account of `[accounts.NAME]` for all of its agents.
    name: AgentName,
}

/// The arguments of `agent renew`.
#[derive(Debug, Args)]
struct RenewArgs {
    /// The task whose next run starts a new session (`task-…`).
    #[arg(value_parser = parse_task)]
    task: TaskId,
}

/// The task or team a command is about.
#[derive(Debug, Args)]
struct TargetArgs {
    /// A team (`team-…`) or a task (`task-…`).
    #[arg(value_parser = parse_target)]
    target: Target,
}

/// The arguments of `agent answer`.
#[derive(Debug, Args)]
struct AnswerArgs {
    /// The task whose questions are answered (`task-…`).
    #[arg(value_parser = parse_task)]
    task: TaskId,
    /// A questions file with your answers after `**Verdict:**`, instead of your editor.
    #[arg(short = 'f', long = "file", value_name = "FILE")]
    file: Option<PathBuf>,
}

/// The arguments of `agent say`.
#[derive(Debug, Args)]
struct SayArgs {
    /// The team (`team-…`) or task (`task-…`) that is told.
    #[arg(value_parser = parse_target, required_unless_present = "to_supervisor", conflicts_with = "to_supervisor")]
    target: Option<Target>,
    /// What is said: the words are joined with spaces.
    #[arg(
        required_unless_present = "to_supervisor",
        value_name = "WORDS",
        conflicts_with = "to_supervisor"
    )]
    words: Vec<String>,
    /// Says quoted text to all supervisors, or NAME followed by quoted text to one.
    #[arg(long, num_args = 1..=2)]
    to_supervisor: Option<Vec<String>>,
}

/// The arguments of `agent notify`.
#[derive(Debug, Args)]
struct NotifyArgs {
    /// The notification's title: one line of at most 120 characters.
    title: String,
    /// What follows the title: the words are joined with spaces.
    #[arg(value_name = "TEXT")]
    text: Vec<String>,
}

/// The arguments of `agent daemon`.
#[derive(Debug, Args)]
struct DaemonArgs {
    /// The directory of the prompt files; `prompts/` in `AGENTS_HOME` when not given.
    #[arg(long, value_name = "DIR")]
    prompts_dir: Option<PathBuf>,
}

/// The arguments of `agent status`.
#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is one switch of `agent status`: --running, --task, --investigators, --json, --accounts, --devices"
)]
struct StatusArgs {
    /// A team (`team-…`), a task (`task-…`) or a round (`round-…`) to show; every team without one.
    #[arg(value_parser = parse_view_target)]
    target: Option<Target>,
    /// Only the teams that have a round that goes on, with those rounds: what is being worked on now.
    #[arg(long, conflicts_with = "target")]
    running: bool,
    /// With the teams, the lines of all their tasks with their plans, and the parts of a split, as `agent status`
    /// printed them before the short view. Without it a team lists its coordinator, members, workers and reviewers, each
    /// with what it does, and a count of its tasks. With `--json` it changes nothing:
    /// the JSON array already carries every task.
    #[arg(long, conflicts_with_all = ["target", "investigators"])]
    task: bool,
    /// What every configured investigator is doing: its last two activities in the teams that are not closed.
    #[arg(long, conflicts_with = "target")]
    investigators: bool,
    /// Print the teams as JSON, with their descriptions, instead of the lines.
    #[arg(long, conflicts_with_all = ["running", "investigators"])]
    json: bool,
    /// Only the lines of the paused accounts and of the limit readings: each configured account with its 5h and 7d
    /// windows, then each agent without an account that has a reading. Reads the files of `AGENTS_HOME`, not the daemon.
    #[arg(long, conflicts_with_all = ["target", "running", "task", "investigators", "json"])]
    accounts: bool,
    /// Only the shared devices: one line each with its holder and the callers waiting for it, or the path that is
    /// missing. With `--json` one object `{"resources": [...]}`; `--json` alone keeps the array of teams.
    #[arg(long, conflicts_with_all = ["target", "running", "task", "investigators", "accounts"])]
    devices: bool,
}

/// Why a text is neither a team nor a task.
#[derive(Debug, thiserror::Error)]
#[error("{text:?} is neither a team ID (team-YYYYMMDD-HHMMSS-xxxx) nor a task ID (task-YYYYMMDD-HHMMSS-xxxx)")]
struct TargetError {
    /// What was given.
    text: String,
    /// What is wrong with it as an ID of the kind its prefix names.
    #[source]
    source: InvalidId,
}

/// Reads a team or a task ID from the command line.
fn parse_target(text: &str) -> Result<Target, TargetError> {
    let target = if text.starts_with("team-") {
        text.parse().map(Target::Team)
    } else {
        text.parse().map(Target::Task)
    };
    target.map_err(|source| TargetError {
        text: text.to_owned(),
        source,
    })
}

/// Why a text is neither a team nor a task nor a round.
#[derive(Debug, thiserror::Error)]
#[error(
    "{text:?} is neither a team ID (team-YYYYMMDD-HHMMSS-xxxx), a task ID (task-YYYYMMDD-HHMMSS-xxxx) nor a round ID (round-YYYYMMDD-HHMMSS-xxxx)"
)]
struct ViewTargetError {
    /// What was given.
    text: String,
    /// What is wrong with it as an ID of the kind its prefix names.
    #[source]
    source: InvalidId,
}

/// Reads a team, a task or a round ID from the command line, for the commands that only look.
fn parse_view_target(text: &str) -> Result<Target, ViewTargetError> {
    let target = if text.starts_with("team-") {
        text.parse().map(Target::Team)
    } else if text.starts_with("round-") {
        text.parse().map(Target::Round)
    } else {
        text.parse().map(Target::Task)
    };
    target.map_err(|source| ViewTargetError {
        text: text.to_owned(),
        source,
    })
}

/// Why a text is not a task.
#[derive(Debug, thiserror::Error)]
#[error("{text:?} is not a task ID (task-YYYYMMDD-HHMMSS-xxxx)")]
struct TaskArgError {
    /// What was given.
    text: String,
    /// What is wrong with it.
    #[source]
    source: InvalidId,
}

/// Reads a task ID from the command line.
fn parse_task(text: &str) -> Result<TaskId, TaskArgError> {
    text.parse().map_err(|source| TaskArgError {
        text: text.to_owned(),
        source,
    })
}

/// The arguments of `agent debug`.
#[derive(Debug, Args, PartialEq, Eq)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
struct DebugArgs {
    /// The round to debug.
    #[arg(long, value_parser = parse_round, value_name = "ROUND_ID", group = "target")]
    round: Option<RoundId>,

    /// The team to debug.
    #[arg(long, value_parser = parse_team, value_name = "TEAM_ID", group = "target")]
    team: Option<TeamId>,

    /// The task to debug.
    #[arg(long, value_parser = parse_task, value_name = "TASK_ID", group = "target")]
    task: Option<TaskId>,

    /// Directory where the debug bundle directory is written.
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,

    /// Minutes without activity after which a task is considered stale.
    #[arg(long, value_name = "MINUTES")]
    stale_minutes: Option<u64>,

    /// Path to a daemon log file to use when daemon does not answer.
    #[arg(long, value_name = "FILE")]
    daemon_log: Option<PathBuf>,
}

impl From<DebugArgs> for DebugCliArgs {
    fn from(args: DebugArgs) -> Self {
        Self {
            round: args.round,
            team: args.team,
            task: args.task,
            out: args.out,
            stale_minutes: args.stale_minutes,
            daemon_log: args.daemon_log,
        }
    }
}

/// Why `agent` could not finish its output.
#[derive(Debug, thiserror::Error)]
enum OutputError {
    /// The daemon's private sandbox transcript could not be opened before restriction.
    #[error("cannot open sandbox diagnostics {path:?}")]
    Diagnostics {
        /// Destination outside the verification's writable paths.
        path: std::path::PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// Standard output or standard error refused the text (a closed pipe, a full disk).
    #[error("cannot write the output of agent")]
    Write(#[source] io::Error),
}

/// Why a command failed.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    /// Voting or reading proposals failed.
    #[error(transparent)]
    Proposals(#[from] commands::proposals::ProposalsError),
    /// Room input is invalid before the daemon is asked.
    #[error(transparent)]
    RoomInput(#[from] commands::room::RoomInputError),
    /// `AGENTS_HOME` cannot be used.
    #[error(transparent)]
    Environment(#[from] EnvironmentError),
    /// The daemon cannot be reached or refused the request.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// `agent status` failed.
    #[error(transparent)]
    Status(#[from] StatusError),
    /// `agent run` failed.
    #[error(transparent)]
    Run(#[from] RunError),
    /// `agent daemon` failed.
    #[error(transparent)]
    Daemon(#[from] DaemonCommandError),
    /// `hostctl`: the host side of the supervisor could not do its work.
    #[error(transparent)]
    Hostctl(#[from] hostctl::HostctlError),
    /// `supervise`: the supervisor could not run.
    #[error(transparent)]
    Supervise(Box<supervise::SuperviseError>),
    /// `agent stop`, `pause`, `unpause` or `resume` failed.
    #[error(transparent)]
    Control(#[from] ControlError),
    /// A room command failed beyond its input.
    #[error(transparent)]
    Room(#[from] commands::room::RoomError),
    /// `agent swap` failed.
    #[error(transparent)]
    Swap(#[from] commands::swap::SwapError),
    /// `agent add` failed.
    #[error(transparent)]
    Add(#[from] commands::add::AddError),
    /// The words of `agent say` are not something the daemon takes.
    #[error("the words to say are not valid")]
    Words(#[from] SayError),
    /// `agent answer` failed.
    #[error(transparent)]
    Answer(#[from] AnswerError),
    /// `agent gate` failed.
    #[error(transparent)]
    Gate(#[from] GateError),
    /// `agent resource run` failed, or its command did not succeed.
    #[error(transparent)]
    ResourceRun(#[from] ResourceRunError),
    /// `agent guard-commit` refused the commit or cannot write its answer.
    #[error(transparent)]
    GuardCommit(#[from] GuardCommitError),
    /// `agent log` failed.
    #[error(transparent)]
    Log(#[from] LogError),
    /// `agent checkpoints` failed.
    #[error(transparent)]
    Checkpoints(#[from] commands::checkpoints::CheckpointsError),
    /// `agent debug` failed.
    #[error(transparent)]
    Debug(#[from] DebugError),
    /// The editor for `agent answer` cannot be found.
    #[error(transparent)]
    Editor(#[from] EditorError),
    /// The tokio runtime cannot be built.
    #[error("cannot start the runtime of the command")]
    Runtime(#[source] io::Error),
    /// A command could not write its answer.
    #[error(transparent)]
    Output(#[from] OutputError),
    /// `agent _delegation-check` could not answer.
    #[error(transparent)]
    DelegationCheck(#[from] DelegationCheckError),
    /// `agent _board_done_check` could not answer.
    #[error(transparent)]
    BoardDoneCheck(#[from] BoardDoneCheckError),
    /// A protected bus Git query was refused.
    #[error(transparent)]
    BusIdentity(#[from] bus_identity::IdentityError),
    /// `agent sandbox-exec` refused to run or could not `exec` the program.
    #[error(transparent)]
    SandboxExec(#[from] SandboxExecError),
}

/// Why `agent _delegation-check` could not answer.
#[derive(Debug, thiserror::Error)]
enum DelegationCheckError {
    /// The home's configuration does not load, so the checks it refuses cannot be known.
    #[error("cannot read the configuration of the home, whose [plan] check_refuse the check needs")]
    Settings {
        /// The settings reader's failure.
        #[source]
        source: SettingsError,
    },
    /// The answer cannot be written, or the plan cannot be judged.
    #[error(transparent)]
    Answer(#[from] delegation_check::AnswerError),
}

/// Runs `agent` with the command line `args` (the program name first), writing to `out` and `err`.
///
/// # Errors
/// [`OutputError::Write`] when `out` or `err` refuses the text, [`OutputError::Diagnostics`] when the diagnostics cannot be written.
fn run<I, T>(args: I, out: &mut impl Write, err: &mut impl Write) -> Result<ExitCode, OutputError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_in(&Environment::from_process(), args, out, err)
}

/// Runs `agent` with the command line `args` in `environment`.
///
/// # Errors
/// [`OutputError::Write`] when `out` or `err` refuses the text, [`OutputError::Diagnostics`] when the diagnostics cannot be written.
fn run_in<I, T>(
    environment: &Environment,
    args: I,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<ExitCode, OutputError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let code = match parse_invocation(args) {
        // No command: the help says what there is.
        Ok(Invocation::Parsed(Parsed::Cli(Cli { command: None }))) => {
            write_text(out, &command().render_help().to_string())?;
            ExitCode::SUCCESS
        }
        Ok(Invocation::Parsed(Parsed::Cli(Cli { command: Some(command) }))) => {
            finish(execute_blocking(environment, Work::Command(command), out), err)?
        }
        Ok(Invocation::Parsed(Parsed::Run(args))) => finish(execute_blocking(environment, Work::Run(args), out), err)?,
        Ok(Invocation::Steer(steer)) => finish(execute_blocking(environment, Work::Steer(steer), out), err)?,
        Ok(Invocation::Gate(args)) => finish(execute_blocking(environment, Work::Gate(args), out), err)?,
        Ok(Invocation::Resource(command)) => finish(execute_blocking(environment, Work::Resource(command), out), err)?,
        Ok(Invocation::GuardCommit(args)) => finish(execute_blocking(environment, Work::GuardCommit(args), out), err)?,
        // `log` reads a file and needs no runtime: it runs on the thread of the command.
        Ok(Invocation::Log(args)) => finish(execute_log(environment, args, out), err)?,
        Ok(Invocation::Checkpoints(args)) => match execute_checkpoints_blocking(environment, args, out) {
            Ok(outcome) => {
                if let Some(notice) = outcome.notice() {
                    write_text(err, &notice)?;
                }
                ExitCode::SUCCESS
            }
            Err(error) => finish(Err(error), err)?,
        },
        Ok(Invocation::Debug(args)) => finish(execute_blocking(environment, Work::Debug(args), out), err)?,
        Ok(Invocation::DelegationCheck(args)) => finish(execute_nonblocking(environment, &args, out), err)?,
        Ok(Invocation::BoardDoneCheck(args)) => match execute_board_done_check(environment, &args, out) {
            Ok(code) => code,
            Err(error) => finish(Err(error), err)?,
        },
        Ok(Invocation::RestartCheck) => match execute_restart_check(environment, out) {
            Ok(code) => code,
            Err(error) => finish(Err(error), err)?,
        },
        Ok(Invocation::Supervise(args)) => finish(execute_supervise(environment, &args), err)?,
        Ok(Invocation::Hostctl(verb)) => match hostctl::execute(verb, out) {
            Ok(code) => code,
            Err(error) => finish(Err(error.into()), err)?,
        },
        Ok(Invocation::BusHead(args)) => finish(execute_bus_head(environment, &args, out), err)?,
        Ok(Invocation::BusRelay(args)) => match bus_relay::run(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                write_text(
                    err,
                    &format!("the bus of this run is not available: {}\n", error_chain(&error)),
                )?;
                ExitCode::FAILURE
            }
        },
        // `sandbox-exec` runs on this single thread before any tokio runtime exists so Landlock restricts the whole
        // process before `exec`.
        Ok(Invocation::SandboxExec(args)) => {
            if let Some(path) = std::env::var_os(agent_runtime::verification::VERIFY_DIAGNOSTICS) {
                let path = std::path::PathBuf::from(path);
                let mut diagnostics = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .map_err(|source| OutputError::Diagnostics { path, source })?;
                finish(
                    sandbox_exec::run(&args, &mut diagnostics).map_err(CommandError::from),
                    &mut diagnostics,
                )?
            } else {
                finish(sandbox_exec::run(&args, err).map_err(CommandError::from), err)?
            }
        }
        // `--version` and `--help` arrive here too, as "errors" meant for stdout.
        Err(answer) if !answer.use_stderr() => {
            write_text(out, &answer.render().to_string())?;
            ExitCode::SUCCESS
        }
        Err(refusal) => {
            write_text(err, &refusal.render().to_string())?;
            ExitCode::from(USAGE_ERROR)
        }
    };
    Ok(code)
}

/// The exit status of a command that ended with `result`; a failure is written to `err` with its causes.
///
/// # Errors
/// [`OutputError::Write`] when `err` refuses the text.
fn finish(result: Result<(), CommandError>, err: &mut impl Write) -> Result<ExitCode, OutputError> {
    match result {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(error) => {
            write_text(err, &format!("agent: {}\n", error_chain(&error)))?;
            Ok(match &error {
                CommandError::Log(error) => ExitCode::from(error.exit_code()),
                CommandError::Checkpoints(error) => ExitCode::from(error.exit_code()),
                CommandError::Debug(error) => ExitCode::from(error.exit_code()),
                CommandError::SandboxExec(error) => ExitCode::from(error.exit_code()),
                CommandError::ResourceRun(error) => ExitCode::from(error.exit_code()),
                CommandError::Room(error) => ExitCode::from(error.exit_code()),
                CommandError::GuardCommit(GuardCommitError::Refused) => {
                    ExitCode::from(agent_runtime::commit_guard::COMMIT_REFUSED_STATUS)
                }
                CommandError::Proposals(_)
                | CommandError::RoomInput(_)
                | CommandError::Environment(_)
                | CommandError::Client(_)
                | CommandError::Status(_)
                | CommandError::Run(_)
                | CommandError::Daemon(_)
                | CommandError::Hostctl(_)
                | CommandError::Supervise(_)
                | CommandError::Control(_)
                | CommandError::Swap(_)
                | CommandError::Add(_)
                | CommandError::Words(_)
                | CommandError::Answer(_)
                | CommandError::Gate(_)
                | CommandError::GuardCommit(GuardCommitError::Output(_))
                | CommandError::Editor(_)
                | CommandError::Runtime(_)
                | CommandError::Output(_)
                | CommandError::DelegationCheck(_)
                | CommandError::BoardDoneCheck(_)
                | CommandError::BusIdentity(_) => ExitCode::FAILURE,
            })
        }
    }
}

/// What a command line asks to be done.
#[derive(Debug)]
enum Work {
    /// A command of [`Cli`].
    Command(Command),
    /// `run`.
    Run(RunArgs),
    /// A command that steers.
    Steer(Steer),
    /// `gate`.
    Gate(GateArgs),
    /// `resource`.
    Resource(Resource),
    /// `guard-commit`.
    GuardCommit(GuardCommitArgs),
    /// `debug`.
    Debug(DebugArgs),
}

/// Runs `work` on a runtime of its own.
fn execute_blocking(environment: &Environment, work: Work, out: &mut impl Write) -> Result<(), CommandError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    runtime.block_on(async {
        match work {
            Work::Command(command) => execute(environment, command, out).await,
            Work::Run(args) => execute_run(environment, args, out).await,
            Work::Steer(steer) => execute_steer(environment, steer, out).await,
            Work::Gate(args) => execute_gate(environment, args, out).await,
            Work::Resource(command) => execute_resource(environment, command, out).await,
            Work::GuardCommit(args) => {
                Ok(guard_commit(environment, args.run_dir.as_deref(), &args.message_file, out).await?)
            }
            Work::Debug(args) => execute_debug_cmd(environment, args, out).await,
        }
    })
}

/// Carries out `agent supervise` on the home of the environment.
fn execute_supervise(environment: &Environment, args: &supervise::SuperviseArgs) -> Result<(), CommandError> {
    let home = environment.home()?;
    let prompts_dir = environment.prompts_dir(&home, None)?;
    supervise::execute(&home, &prompts_dir, args).map_err(|error| CommandError::Supervise(Box::new(error)))
}

/// Carries out `agent restart-check` on the daemon's socket.
///
/// # Errors
/// [`CommandError::Runtime`] when the runtime cannot be built, [`CommandError::Environment`] when there is no home,
/// [`CommandError::Client`] when the daemon cannot be asked and [`CommandError::Control`] when it answers badly.
fn execute_restart_check(environment: &Environment, out: &mut impl Write) -> Result<ExitCode, CommandError> {
    let home = environment.home()?;
    let socket = home.socket_file();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    runtime.block_on(async {
        let mut connection = Connection::connect(&socket).await?;
        Ok(restart_check::restart_check(&mut connection, out).await?)
    })
}

/// Carries out `agent _delegation-check` on a runtime of its own: the configuration it reads is async.
///
/// # Errors
/// [`CommandError::Runtime`] when the runtime cannot be built, and what `execute_delegation_check` gives.
fn execute_nonblocking(
    environment: &Environment,
    args: &DelegationCheckArgs,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    runtime.block_on(execute_delegation_check(environment, args, out))
}

/// Carries out `agent _board_done_check` on a runtime of its own and gives the exit status of its answer: 0 for a yes,
/// 3 for a no.
///
/// # Errors
/// [`CommandError::Runtime`] when the runtime cannot be built, [`CommandError::Environment`] when there is no home and
/// [`CommandError::BoardDoneCheck`] when the check cannot be answered.
fn execute_board_done_check(
    environment: &Environment,
    args: &BoardDoneCheckArgs,
    out: &mut impl Write,
) -> Result<ExitCode, CommandError> {
    let home = environment.home()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    // The environment flag is read once, here: the check itself takes the caller, never a bool.
    let caller = if environment.hosted_bus() {
        Caller::HostedBus
    } else {
        Caller::Advisory
    };
    let code = runtime.block_on(board_done_check::run(&home, args, caller, out))?;
    Ok(code)
}

/// Carries out `agent _delegation-check`: it reads the home's `[plan] check_refuse` and asks the command for its verdict.
///
/// # Errors
/// [`CommandError::DelegationCheck`] when the configuration does not load or the answer cannot be written.
async fn execute_delegation_check(
    environment: &Environment,
    args: &DelegationCheckArgs,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let home = environment.home()?;
    let repository = crate::commands::gate::worktree_in(&home, &args.plan)
        .await
        .map(|(repository, _)| repository);
    let config = match repository {
        Some(repository) => Settings::load_config_for(&home, &repository).await,
        None => Settings::load_config(&home).await,
    }
    .map_err(|source| DelegationCheckError::Settings { source })?;
    delegation_check::answer(args, config.plan().check_refuse(), out).map_err(DelegationCheckError::from)?;
    Ok(())
}

/// Carries out `agent debug`.
///
/// # Errors
/// [`CommandError`].
async fn execute_debug_cmd(
    environment: &Environment,
    args: DebugArgs,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let home = environment.home()?;
    let checkout = match environment.directory() {
        Ok(path) => Some(path.to_path_buf()),
        Err(error) => {
            // A missing caller directory must not prevent diagnostics of a surviving worktree.
            tracing::warn!(error = %error, "debug clone fallback has no caller directory");
            None
        }
    };
    let location = agent_runtime::debug::DebugLocation {
        zone: environment.zone(),
        checkout,
    };
    debug(&home, args.into(), location, out)
        .await
        .map_err(CommandError::Debug)
}

/// Carries out `command`.
///
/// # Errors
/// [`CommandError`].
async fn execute(environment: &Environment, command: Command, out: &mut impl Write) -> Result<(), CommandError> {
    match command {
        Command::Daemon(args) => Ok(daemon(environment, args.prompts_dir).await?),
        Command::Status(args) => {
            let home = environment.home()?;
            if args.accounts {
                let activity = Activity::new(home, environment.zone());
                status_accounts(&activity, out).await?;
                return Ok(());
            }
            let mut connection = Connection::connect(&home.socket_file()).await?;
            let activity = Activity::new(home.clone(), environment.zone()).with_requests(requests_source(&home).await);
            let detail = if args.task { Detail::Tasks } else { Detail::Short };
            if args.devices {
                let form = if args.json { DeviceForm::Json } else { DeviceForm::Lines };
                status_devices(&mut connection, form, environment.zone(), out).await?;
            } else if args.json {
                status_json(&mut connection, args.target, out).await?;
            } else if args.investigators {
                status_investigators(&mut connection, &home, environment.zone(), out).await?;
            } else if args.running {
                status_running_shown(&mut connection, &activity, detail, out).await?;
            } else {
                status_shown(&mut connection, args.target, &activity, detail, out).await?;
            }
            Ok(())
        }
    }
}

/// Where `agent status` reads the requests for workers of the tasks it shows: the bus of `home`; nothing for a home
/// without a configuration file, which names no bus to ask (as the line of the disk takes the default then); or why it
/// cannot be known when the configuration does not load (the status is shown all the same).
async fn requests_source(home: &Home) -> RequestsSource {
    match Settings::load(home).await {
        Ok(settings) => RequestsSource::Bus(AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            home.absolute_root().clone(),
        )),
        Err(SettingsError::MissingConfig { .. }) => RequestsSource::Unread,
        Err(error) => RequestsSource::Unknown(error_chain(&error)),
    }
}

/// Carries out a command that steers, as the command line.
///
/// # Errors
/// [`CommandError`].
async fn execute_steer(environment: &Environment, steer: Steer, out: &mut impl Write) -> Result<(), CommandError> {
    let home = environment.home()?;
    let socket = home.socket_file();
    match steer {
        Steer::Vote(args) => {
            let vote = args.validated()?;
            commands::proposals::vote(&mut Connection::connect(&socket).await?, vote, out).await?;
        }
        Steer::Proposals => commands::proposals::list(&mut Connection::connect(&socket).await?, out).await?,
        Steer::Answer(AnswerArgs { task, file }) => {
            // The editor is found before the daemon is asked: with none there is nothing to answer with.
            let source = match file {
                Some(file) => Source::File(file),
                None => Source::Editor(environment.editor(&home).await?),
            };
            answer(&mut Connection::connect(&socket).await?, task, source, out).await?;
        }
        Steer::Stop(args) => stop(&mut Connection::connect(&socket).await?, args.target, out).await?,
        Steer::Pause(args) => pause(&mut Connection::connect(&socket).await?, args.target, out).await?,
        Steer::Unpause(args) => unpause(&mut Connection::connect(&socket).await?, args.target, out).await?,
        Steer::Resume(args) => resume(&mut Connection::connect(&socket).await?, args.target, out).await?,
        Steer::Renew(RenewArgs { task }) => {
            renew(&mut Connection::connect(&socket).await?, Target::Task(task), out).await?;
        }
        Steer::Swap(SwapArgs { task, agent }) => {
            swap(&mut Connection::connect(&socket).await?, task, agent, out).await?;
        }
        Steer::Add(AddArgs { round, agent }) => {
            add(&mut Connection::connect(&socket).await?, round, agent, out).await?;
        }
        Steer::Remove(args) => {
            remove(&mut Connection::connect(&socket).await?, args.team, args.force, out).await?;
        }
        Steer::Accept(args) => {
            accept(&mut Connection::connect(&socket).await?, args.team, out).await?;
        }
        Steer::Unhold(args) => unhold(&mut Connection::connect(&socket).await?, args.name, out).await?,
        Steer::Room(args) => {
            let mode = if args.follow {
                commands::room::ReadMode::Follow
            } else {
                commands::room::ReadMode::Once
            };
            let request = commands::room::with_turn(
                args.request()?,
                std::env::var_os(environment::ROOM_TURN_VARIABLE).as_deref(),
            )?;
            let request_id = commands::room::post_request_id(&request).cloned();
            if let Err(error) = commands::room::run(&mut Connection::connect(&socket).await?, request, mode, out).await
            {
                if let (Some(request), ControlError::Client(ClientError::Timeout { .. })) = (request_id, &error) {
                    return Err(commands::room::RoomError::NotConfirmed { request }.into());
                }
                return Err(error.into());
            }
        }
        Steer::Notify(args) => {
            commands::notify::notify(
                &mut Connection::connect(&socket).await?,
                args.title,
                args.text.join(" "),
                out,
            )
            .await?;
        }
        Steer::Say(args) => {
            if let Some(parts) = args.to_supervisor {
                let request = commands::room::human(&parts)?;
                commands::room::run(
                    &mut Connection::connect(&socket).await?,
                    request,
                    commands::room::ReadMode::Once,
                    out,
                )
                .await?;
            } else {
                let text = say_text(&args.words)?;
                let target = args.target.ok_or(commands::room::RoomInputError::Syntax)?;
                say(&mut Connection::connect(&socket).await?, target, text, out).await?;
            }
        }
    }
    Ok(())
}

/// Carries out `agent log`: reads the history in the home and prints the story; supervisor row queries use the daemon.
///
/// # Errors
/// [`CommandError`].
fn execute_log(environment: &Environment, args: LogArgs, out: &mut impl Write) -> Result<(), CommandError> {
    use crate::commands::log::Format;
    use crate::commands::log::rows::{LogZones, Scope};
    use agent_core::story::{PromptView, StepView, StoryOptions};

    let home = environment.home()?;
    let supervisor = RunEnvironment::from_process().supervisor;
    let served_by_daemon = supervisor.is_some() && !home.history_file().exists();
    if args.models {
        log_models(environment, &home, &args, served_by_daemon, out)?;
        return Ok(());
    }
    if args.reminders {
        log_reminders(environment, &home, &args, served_by_daemon, out)?;
        return Ok(());
    }
    let local_zone = environment.zone();
    let zone = if args.utc { Zone::Utc } else { local_zone };
    if args.calls {
        log_calls(environment, &home, &args, served_by_daemon, out)?;
        return Ok(());
    }
    let format = if args.json {
        Format::Json
    } else {
        Format::Text(StoryOptions {
            prompts: if args.prompts {
                PromptView::Whole
            } else {
                PromptView::Preview
            },
            steps: if args.no_steps {
                StepView::LeftOut
            } else if args.full {
                StepView::Whole
            } else {
                StepView::Listed
            },
        })
    };
    if args.rows.requested() || args.round.is_some() == args.team.is_some() {
        let scope = Scope {
            round: args.round.clone(),
            team: args.team.clone(),
        };
        let zones = LogZones {
            input: local_zone,
            output: zone,
        };
        args.rows.print(
            &home.history_file(),
            &home.socket_file(),
            scope,
            commands::log::rows::PrintOptions {
                format,
                zones,
                view_zone: view_zone(environment, args.utc),
            },
            out,
        )?;
        return Ok(());
    }
    if served_by_daemon {
        let (view, view_zone) = story_view(environment, &args, format);
        crate::commands::log::through::print(&home.socket_file(), view, view_zone, out)?;
        return Ok(());
    }
    let request = LogRequest::new(args.round, args.team, format)?;
    log_in(&home.history_file(), &request, zone, out)?;
    Ok(())
}

/// Prints `agent log --models`, through the daemon when a supervisor has no local history.
fn log_models(
    environment: &Environment,
    home: &Home,
    args: &LogArgs,
    served_by_daemon: bool,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let format = if args.json {
        commands::log::rows::CallFormat::Json
    } else {
        commands::log::rows::CallFormat::Lines
    };
    if served_by_daemon {
        let view = HistoryView::Models {
            days: args.days,
            json: args.json,
        };
        crate::commands::log::through::print(&home.socket_file(), view, view_zone(environment, args.utc), out)?;
        return Ok(());
    }
    let now = agent_core::state::Timestamp::now(&agent_runtime::clock::SystemClock).map_err(LogError::from)?;
    let zone = if args.utc { Zone::Utc } else { environment.zone() };
    commands::log::models::print(&home.history_file(), args.days, now, zone, format, out)?;
    Ok(())
}

/// Prints `agent log --reminders`, through the daemon when a supervisor has no local history.
fn log_reminders(
    environment: &Environment,
    home: &Home,
    args: &LogArgs,
    served_by_daemon: bool,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    if args.rows.requested()
        || args.round.is_some()
        || args.team.is_some()
        || args.json
        || args.prompts
        || args.no_steps
        || args.full
    {
        return Err(LogError::RemindersAlone.into());
    }
    if served_by_daemon {
        let view = HistoryView::Reminders { days: args.days };
        crate::commands::log::through::print(&home.socket_file(), view, view_zone(environment, args.utc), out)?;
        return Ok(());
    }
    let now = agent_core::state::Timestamp::now(&agent_runtime::clock::SystemClock).map_err(LogError::from)?;
    crate::commands::log::reminders::print_reminders(&home.history_file(), args.days, now, out)?;
    Ok(())
}

/// Prints `agent log --calls`, through the daemon when a supervisor has no local history.
fn log_calls(
    environment: &Environment,
    home: &Home,
    args: &LogArgs,
    served_by_daemon: bool,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let local_zone = environment.zone();
    let zone = if args.utc { Zone::Utc } else { local_zone };
    let zones = commands::log::rows::LogZones {
        input: local_zone,
        output: zone,
    };
    let format = if args.json {
        commands::log::rows::CallFormat::Json
    } else {
        commands::log::rows::CallFormat::Lines
    };
    if served_by_daemon {
        args.rows.print_calls_daemon(
            &home.socket_file(),
            format,
            zones,
            view_zone(environment, args.utc),
            out,
        )?;
    } else {
        args.rows.print_calls(&home.history_file(), format, zones, out)?;
    }
    Ok(())
}

/// The `history_view` request of the story form: its scope, its format and where its times are shown.
///
/// The zone is the process's own offset, so a time on the other side of a daylight-saving change is shown at today's
/// offset; `--utc` is exact. A process whose zone is unknown asks for the marked UTC form.
fn story_view(environment: &Environment, args: &LogArgs, format: commands::log::Format) -> (HistoryView, ViewZone) {
    let view = HistoryView::Story {
        round: args.round.clone(),
        team: args.team.clone(),
        format: commands::log::view_format(format),
    };
    (view, view_zone(environment, args.utc))
}

/// The zone a view sent to the daemon shows its times in.
fn view_zone(environment: &Environment, utc: bool) -> ViewZone {
    if utc {
        ViewZone::Utc
    } else if !environment.zone_known() || environment.offset_error().is_some() {
        ViewZone::Unknown
    } else {
        ViewZone::Offset {
            seconds: environment.local_offset().whole_seconds(),
        }
    }
}

/// Carries out `agent checkpoints`: reads the history in the home and prints the checkpoints; the daemon is not asked.
///
/// # Errors
/// [`CommandError`].
async fn execute_checkpoints(
    environment: &Environment,
    args: CheckpointsArgs,
    out: &mut impl Write,
) -> Result<commands::checkpoints::Outcome, CommandError> {
    use commands::checkpoints::{CheckpointsRequest, Mode, checkpoints_in};

    let home = environment.home()?;
    let prompts_dir = environment.prompts_dir(&home, None)?;
    let mode = match (args.show, args.json) {
        (_, true) => Mode::Json,
        (Some(number), false) => Mode::Show(number),
        (None, false) => Mode::Listing,
    };
    let request = CheckpointsRequest {
        target: args.target,
        mode,
    };
    Ok(checkpoints_in(&home.history_file(), &prompts_dir, &request, out).await?)
}

/// Runs `agent checkpoints` on a runtime of its own.
///
/// # Errors
/// [`CommandError::Runtime`] when the runtime cannot be built, and what `execute_checkpoints` gives.
fn execute_checkpoints_blocking(
    environment: &Environment,
    args: CheckpointsArgs,
    out: &mut impl Write,
) -> Result<commands::checkpoints::Outcome, CommandError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    runtime.block_on(execute_checkpoints(environment, args, out))
}

/// Carries out `agent gate`.
///
/// # Errors
/// [`CommandError`].
async fn execute_gate(environment: &Environment, args: GateArgs, out: &mut impl Write) -> Result<(), CommandError> {
    let home = environment.home()?;
    // The task is found before the daemon is looked for: with none there is nothing to ask.
    let task = if let Some(task) = args.task {
        task
    } else {
        let directory = environment.directory()?;
        task_in(&home, directory).await.ok_or_else(|| GateError::NoTask {
            directory: directory.to_path_buf(),
        })?
    };
    let mut connection = Connection::connect(&home.socket_file()).await?;
    // A model CLI cuts a shell command that runs long (the Bash tool of Claude Code has a limit in minutes) while the gate goes
    // on in the daemon: said first, where the output of the gate goes is the one line of this command that survives. It
    // tells the run to read the gate log in the task's directory, which a sandboxed run can read; the record in the
    // protected records directory is named only as the harness's copy, which a run cannot read (#846).
    let logs = home.task_dir(&task);
    writeln!(
        out,
        "The output of the gate goes to {}/gate-N.log, the newest N; if this command is cut short, do not run it again: \
         the gate still runs, and it is over when that log has the line that says its steps passed or failed. \
         The harness keeps the result in {}, which a run cannot read.",
        logs.display(),
        home.gate_record_file(&task).display()
    )
    .map_err(GateError::Output)?;
    gate(&mut connection, task, out).await?;
    Ok(())
}

/// Runs `agent resource run` for the task of the current worktree.
async fn execute_resource(
    environment: &Environment,
    command: Resource,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let Resource::Run(args) = command;
    let home = environment.home()?;
    let directory = environment.directory()?;
    let task = task_in(&home, directory)
        .await
        .ok_or_else(|| ResourceRunError::NoTask(directory.to_path_buf()))?;
    let mut connection = Connection::connect(&home.socket_file()).await?;
    Ok(resource_run(&mut connection, task, args.name, args.command, out).await?)
}

/// Carries out `agent run`.
///
/// # Errors
/// [`CommandError`].
async fn execute_run(environment: &Environment, args: RunArgs, out: &mut impl Write) -> Result<(), CommandError> {
    if args.check {
        let path = args
            .file
            .as_deref()
            .ok_or(RunError::Words(commands::run::WordsError::NoTask))?;
        commands::run::check_file(path, out).await?;
        return Ok(());
    }
    let directory = environment.directory()?;
    let home = environment.home()?;
    let merge = if args.no_merge {
        MergeMode::NoMerge
    } else {
        MergeMode::Autopilot
    };
    // Everything the command can find wrong by itself is found before the daemon is looked for.
    let request = prepare(
        directory,
        RunInput {
            allow_unpushed_base: args.allow_unpushed_base,
            words: commands::run::words_with_short_desc(args.words, args.file.as_deref(), args.short_desc.as_deref())?,
            file: args.file,
            coordinator: args.coordinator,
            merge,
        },
    )
    .await?;
    let mut connection = Connection::connect(&home.socket_file()).await?;
    start(&mut connection, &home, request, out).await?;
    Ok(())
}

/// Writes all of `text` to `to` and flushes it.
///
/// # Errors
/// [`OutputError::Write`] when `to` refuses the text.
fn write_text(to: &mut impl Write, text: &str) -> Result<(), OutputError> {
    to.write_all(text.as_bytes()).map_err(OutputError::Write)?;
    to.flush().map_err(OutputError::Write)
}

fn main() -> Result<ExitCode, OutputError> {
    // The daemon's history thread also writes diagnostics: lock streams only for each write, not for its lifetime.
    run(std::env::args_os(), &mut io::stdout(), &mut io::stderr())
}

/// Runs the restricted capability adapter on a private runtime.
fn execute_bus_head(
    environment: &Environment,
    args: &bus_identity::HeadArgs,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let home = environment.home()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    runtime.block_on(bus_identity::head(&home, environment.directory()?, args, out))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `agent` with `args` and returns its exit status, standard output and standard error.
    fn agent(args: &[&str]) -> (ExitCode, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(std::iter::once("agent").chain(args.iter().copied()), &mut out, &mut err).unwrap();
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    /// A writer that refuses every write, like a closed pipe.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn version_prints_the_name_and_the_package_version_on_stdout() {
        let (code, out, err) = agent(&["--version"]);

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(out, format!("agent {}\n", env!("CARGO_PKG_VERSION")));
        assert_eq!(err, "");
    }

    #[test]
    fn help_goes_to_stdout_and_succeeds() {
        let (code, out, err) = agent(&["--help"]);

        assert_eq!(code, ExitCode::SUCCESS);
        assert!(
            out.starts_with("Starts and steers AI coding agents on this host\n"),
            "{out}"
        );
        assert!(out.contains("Usage: agent"), "{out}");
        assert_eq!(err, "");
    }

    #[test]
    fn no_arguments_print_the_help_and_succeed() {
        let (code, out, err) = agent(&[]);

        assert_eq!(code, ExitCode::SUCCESS);
        assert!(out.contains("Usage: agent"), "{out}");
        assert_eq!(err, "");
    }

    #[test]
    fn an_unknown_argument_is_refused_on_stderr_with_status_2() {
        let (code, out, err) = agent(&["--bogus"]);

        assert_eq!(code, ExitCode::from(2));
        assert_eq!(out, "");
        assert!(err.contains("unexpected argument '--bogus'"), "{err}");
    }

    #[test]
    fn a_closed_stdout_is_an_error_not_a_panic() {
        let result = run(["agent", "--version"], &mut ClosedPipe, &mut Vec::new());

        assert!(matches!(result, Err(OutputError::Write(e)) if e.kind() == io::ErrorKind::BrokenPipe));
    }

    #[test]
    fn a_closed_stderr_is_an_error_not_a_panic() {
        let result = run(["agent", "--bogus"], &mut Vec::new(), &mut ClosedPipe);

        assert!(matches!(result, Err(OutputError::Write(e)) if e.kind() == io::ErrorKind::BrokenPipe));
    }

    #[tokio::test]
    async fn execute_debug_cmd_writes_summary_times_in_the_environment_zone() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let state = crate::fixtures::solo_state();
        std::fs::write(dir.path().join("state.json"), state.to_json().unwrap()).unwrap();
        std::fs::write(dir.path().join("agents.toml"), "").unwrap();
        let secrets = dir.path().join("secrets.toml");
        std::fs::write(&secrets, "").unwrap();
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
        let east = Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("valid"));
        let environment = Environment::new(Some(dir.path().into()))
            .in_directory(dir.path().to_path_buf())
            .with_zone(east);
        let mut out = Vec::new();

        execute_debug_cmd(
            &environment,
            DebugArgs {
                round: None,
                team: None,
                task: Some(crate::fixtures::task(1)),
                out: Some(dir.path().to_path_buf()),
                stale_minutes: None,
                daemon_log: None,
            },
            &mut out,
        )
        .await
        .unwrap();

        let printed = String::from_utf8(out).unwrap();
        let summary_path = printed
            .lines()
            .find_map(|line| line.strip_prefix("Debug summary: "))
            .expect("debug prints the summary path");
        let summary = std::fs::read_to_string(summary_path).unwrap();
        assert!(!summary.contains("+01:00"), "{summary}");
    }

    #[tokio::test]
    async fn execute_debug_cmd_shows_a_fixed_state_time_converted_to_the_environment_zone() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::fixtures::solo_state();
        // 19:15:00 UTC, a fixed moment: the east zone of +01:00 must show it as 20:15:00.
        state
            .team_mut(&crate::fixtures::team_id(0))
            .expect("the solo team exists")
            .open_round(
                "round-20261111-153000-q1w2".parse().expect("valid round id"),
                Some("1.1".parse().expect("valid item id")),
                crate::fixtures::at(0),
            )
            .expect("the round opens");
        std::fs::write(dir.path().join("state.json"), state.to_json().unwrap()).unwrap();
        std::fs::write(dir.path().join("agents.toml"), "").unwrap();
        let secrets = dir.path().join("secrets.toml");
        std::fs::write(&secrets, "").unwrap();
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
        let east = Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).expect("valid"));
        let environment = Environment::new(Some(dir.path().into()))
            .in_directory(dir.path().to_path_buf())
            .with_zone(east);
        let mut out = Vec::new();

        execute_debug_cmd(
            &environment,
            DebugArgs {
                round: None,
                team: None,
                task: Some(crate::fixtures::task(1)),
                out: Some(dir.path().to_path_buf()),
                stale_minutes: None,
                daemon_log: None,
            },
            &mut out,
        )
        .await
        .unwrap();

        let printed = String::from_utf8(out).unwrap();
        let summary_path = printed
            .lines()
            .find_map(|line| line.strip_prefix("Debug summary: "))
            .expect("debug prints the summary path");
        let summary = std::fs::read_to_string(summary_path).unwrap();
        assert!(summary.contains("| 2026-11-11 20:15:00 |"), "{summary}");
    }
}
