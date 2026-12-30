//! The configuration: the typed model of `agents.toml` ([`Config`]) and of `secrets.toml` ([`Secrets`]), see
//! `docs/configuration.md`.
//!
//! [`Config::from_toml_str`] turns the text of the file into a [`Config`], and only into a valid one: unknown keys are
//! refused (`deny_unknown_fields`), every value is parsed into its type (the newtypes of this module), and the lists of agents are
//! checked against each other. The type does no I/O; whoever reads the file passes its text in.

mod accounts;
#[cfg(test)]
#[path = "config/accounts/tests.rs"]
mod accounts_tests;
pub use accounts::{
    Account, AccountError, AccountName, AccountSecretsError, EnvValue, HoldAt, HoldAtOutOfRange, OwnerName,
};
mod investigations;
pub use investigations::Investigations;
mod idle;
#[cfg(test)]
mod investigation_tests;
pub use idle::IdleMinutes;
mod findings;
pub use findings::{Findings, FindingsKey, InvalidFindings};
mod supervision;
pub use supervision::{Agreement, InvalidAgreement, InvalidSupervision, SupervisionKey, SupervisionSettings};
mod commit_reminder;
pub use commit_reminder::{CommitReminder, DEFAULT_CONTEXT_PERCENT, DEFAULT_CUT_AFTER, DEFAULT_LINES, DEFAULT_MINUTES};
mod security;
pub use security::{Security, SecurityCheck, SecurityLevel};
mod replacement;
#[cfg(test)]
mod replacement_limit_tests;
#[cfg(test)]
mod replacement_tests;
mod restart;
mod session;
#[cfg(test)]
mod snapshot_keep_tests;
pub use restart::{Restart, RestartSession};
pub use session::{ContextKey, DEFAULT_MAX_CONTEXT, Session, context_bound};
use session::{check_context, check_output};
mod split;
pub use split::Split;
mod supervisor;
mod supervisor_order;
pub use supervisor::{
    ChecksPermission, InvalidChecksPermission, InvalidPermission, Permission, Revive, SupervisorConfig, SupervisorName,
};
mod control;
mod prompts;
mod resources;
mod review_count;
mod rules;
mod sandbox;
mod secrets;
#[cfg(test)]
mod serena;
mod stages;
mod values;
mod verify;
#[cfg(test)]
mod web_tags_tests;

#[cfg(test)]
#[path = "config/worker_steps/tests.rs"]
mod worker_step_config_tests;

pub use control::Control;
pub use prompts::{RepoPrompts, RulesFileName};
pub use replacement::Replacement;
pub use resources::{DevicePath, MAX_DEVICES, Resource, Resources};
pub use review_count::{ReviewCount, ReviewCountError};
pub use rules::RepoConfigs;
pub use sandbox::{InvalidSandboxMode, Sandbox, SandboxMode, SandboxPath, SandboxPathError, SandboxPathKey};
pub use stages::{CheckKind, CheckName, OnFail, StageCheck, StageName, Stages};
pub use verify::{Census, Verify};

use crate::state::RenewalLimit;
use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU32;

use serde::Deserialize;

use crate::history::MaxTextBytes;
use crate::ids::{AgentName, BranchName, InvestigatorName};
use crate::kinds::{CliKind, Keyword, Role, Tier, UnknownKeyword};
use crate::log::LogLevel;
use crate::repo_path::{PathPatterns, RepoPath};
use crate::review_response::opinion::Permission as OpinionPermission;
use crate::serena::RemindAfter;

pub use secrets::{InvalidSecret, MAX_SECRETS_BYTES, Position, Secret, Secrets, SecretsError};
pub use values::{
    AbsolutePath, ApiUrl, CliArgs, CommandLine, EnvName, GithubLogin, InvalidValue, Language, LoopbackAddr, Minutes,
    ModelName, NameTemplate, Program, RepoName, TailscaleLogin, TailscaleTag, ValueRule,
};
pub(crate) use values::{check_text, text_value};

/// Largest configuration text accepted, in bytes: a bound on untrusted input, far above any real file.
pub const MAX_CONFIG_BYTES: usize = 1 << 20;

/// Minutes without activity after which a run is taken for hung, by default.
const DEFAULT_HANG_MINUTES: NonZeroU32 = NonZeroU32::new(30).unwrap();

/// Hangs in a row without progress after which a task is marked hung, by default.
const DEFAULT_HANG_STRIKES: NonZeroU32 = NonZeroU32::new(3).unwrap();

/// Failed ends of one same call in a row after which a run is stopped as hung, by default.
const DEFAULT_LOOP_FAILURES: u32 = 30;

/// `[build]`: Cargo cache policy for agent CLIs and repository gates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Build {
    /// Whether managed builds keep incremental compilation artifacts.
    pub incremental: bool,
}

/// `[watchdog] asleep_minutes` when the file does not give it.
const DEFAULT_ASLEEP_MINUTES: NonZeroU32 = NonZeroU32::new(5).unwrap();

/// `[watchdog] nothing_wake_minutes` when the file does not give it.
const DEFAULT_NOTHING_WAKE_MINUTES: NonZeroU32 = NonZeroU32::new(5).unwrap();

/// Minutes a task is paused by an exhausted quota when the CLI gives no reset time, by default.
const DEFAULT_QUOTA_PAUSE_MINUTES: NonZeroU32 = NonZeroU32::new(30).unwrap();

/// Minutes a task is paused by a rate limit, by default.
const DEFAULT_RATE_LIMIT_PAUSE_MINUTES: NonZeroU32 = NonZeroU32::new(5).unwrap();

/// Turns allowed per model invocation by default; checked at compile time.
const DEFAULT_MAX_TURNS: NonZeroU32 = NonZeroU32::new(300).unwrap();

/// Consecutive automatic continuations allowed after turn exhaustion.
const DEFAULT_TURN_LIMIT_RESUMES: u32 = 3;

/// Wake-ups for one unread message after which the harness stops waking a task for it, by default.
const DEFAULT_WAKE_UPS_PER_MESSAGE: u32 = 2;

/// Runs an agent may have going at once over all teams, by default: one, so that its sessions are never two at a time.
const DEFAULT_RUNS_PER_AGENT: u32 = 1;

/// Runs an agent of `[tiers] workers` may have going at once, by default.
const DEFAULT_RUNS_PER_WORKER: u32 = 1;

/// Minutes a round may go on without its pull request in review before its task is handed over, by default: `0`, no
/// limit, so that an installation that does not name the key keeps its behaviour. The example configuration gives `120`.
const DEFAULT_ROUND_MINUTES: u32 = 0;

/// Minutes of the current run for which a member's or worker's first run with no round may go on while its team has an
/// open round, by default; `0` gives no bound.
const DEFAULT_IDLE_RUN_MINUTES: u32 = 5;
/// The minutes a member has to answer a share: one period, then the reminder; the return follows after two.
const DEFAULT_SHARE_ANSWER_MINUTES: u32 = 60;

/// Lines of a run's error output read to recognise limits, by default.
const DEFAULT_TAIL_LINES: NonZeroU32 = NonZeroU32::new(30).unwrap();

/// Fix passes after "changes requested", by default, before the human is asked.
const DEFAULT_FIX_PASSES: u32 = 5;

/// Times the checks before a review send a round back to the team, by default, before the human is asked.
const DEFAULT_CHECK_PASSES: u32 = 2;

/// `[review] replace_after_minutes` when the file does not give it.
const DEFAULT_REPLACE_AFTER_MINUTES: NonZeroU32 = NonZeroU32::new(15).unwrap();

/// Minutes a repository's gate may run, by default.
const DEFAULT_GATE_TIMEOUT_MINUTES: NonZeroU32 = NonZeroU32::new(30).unwrap();

/// Why a rules file's stage check token is missing from `secrets.toml`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "rules/{repo}.toml check `{check}` of `{stage}` names token `{token}` that secrets.toml does not set in [stage_tokens]"
)]
pub struct MissingStageToken {
    /// The repository whose rules file names the token.
    pub repo: RepoName,
    /// The stage of the check.
    pub stage: &'static str,
    /// The check that names the token.
    pub check: CheckName,
    /// The token name absent from `secrets.toml`.
    pub token: CheckName,
}

/// Why an `agents.toml` text is not a valid [`Config`].
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The accounts of `[accounts.NAME]` or an agent's `account` are refused.
    #[error(transparent)]
    Account(#[from] AccountError),
    /// A findings configuration number is outside its bounds.
    #[error(transparent)]
    Findings(#[from] InvalidFindings),
    /// A supervision configuration number is outside its bounds.
    #[error(transparent)]
    Supervision(#[from] InvalidSupervision),
    /// The agreement text does not name a supported supervision rule.
    #[error(transparent)]
    SupervisionAgreement(#[from] InvalidAgreement),
    /// An explicit review count exceeds the configured investigator roster.
    #[error("min_first_full_reviews requires {required} investigators, but only {configured} are configured")]
    ReviewersUnavailable {
        /// Number of independent reviewers requested.
        required: usize,
        /// Size of the configured investigator roster.
        configured: usize,
    },
    /// `[commit_reminder] context_percent` is above `100`: a session cannot hold more than all of its bound.
    #[error("[commit_reminder] context_percent is {percent}: a percent of the context bound is at most 100")]
    ContextPercentAbove {
        /// The value the file gives.
        percent: u8,
    },
    /// An agent's, investigator's or supervisor's `context` is `0`, so the CLI would be told that the model reads nothing.
    #[error("{} of {name}: `context` is 0 tokens: a model's window is above 0", key.section())]
    AgentContextZero {
        /// The section the agent is in: `agents`, `investigators` or `supervisors`.
        key: ContextKey,
        /// The agent, investigator or supervisor that sets the key.
        name: String,
    },
    /// An agent's, investigator's or supervisor's `output` is `0`, so the CLI would be told that the model writes nothing.
    #[error("{} of {name}: `output` is 0 tokens: what a model writes is above 0", key.section())]
    AgentOutputZero {
        /// The section the agent is in: `agents`, `investigators` or `supervisors`.
        key: ContextKey,
        /// The agent, investigator or supervisor that sets the key.
        name: String,
    },
    /// An agent's, investigator's or supervisor's `output` is above its `context`: a model writes inside its window.
    #[error("{} of {name}: `output` ({output}) is above `context` ({context})", key.section())]
    AgentOutputAboveContext {
        /// The section the agent is in: `agents`, `investigators` or `supervisors`.
        key: ContextKey,
        /// The agent, investigator or supervisor that sets the keys.
        name: String,
        /// The configured output limit in tokens.
        output: u64,
        /// The configured window in tokens.
        context: u64,
    },
    /// An agent's, investigator's or supervisor's capability does not follow `<namespace>:<value>` syntax or uses an invalid namespace.
    #[error("{} of {name}: capability {capability:?} is invalid: {reason}", key.section())]
    InvalidCapability {
        /// The section the agent is in: `agents`, `investigators` or `supervisors`.
        key: ContextKey,
        /// The agent, investigator or supervisor that declares it.
        name: String,
        /// The invalid capability string.
        capability: String,
        /// The reason it was rejected.
        reason: &'static str,
    },
    /// The text is longer than [`MAX_CONFIG_BYTES`].
    #[error("the configuration is {len} bytes: the limit is {max}")]
    TooLarge {
        /// The length of the text, in bytes.
        len: usize,
        /// The limit, in bytes.
        max: usize,
    },
    /// The text is not valid TOML, or not the format of `agents.toml`: an unknown key, a value of the wrong type or
    /// one its type refuses. The cause says what, with the line and column.
    #[error("invalid configuration")]
    Parse(#[source] toml::de::Error),
    /// A list names an agent that has no `[agents.NAME]` table.
    #[error("the {list} list names {name}, which is not defined in [agents]")]
    UnknownName {
        /// The list, `normal` or `worker`.
        list: Tier,
        /// The name that is not an agent.
        name: AgentName,
    },
    /// A list names the same agent more than once.
    #[error("the {list} list names {name} more than once")]
    DuplicateName {
        /// The list, `normal` or `worker`.
        list: Tier,
        /// The name that is listed twice.
        name: AgentName,
    },
    /// A name is in two lists: both `normal` and `workers`, or both an agent and an investigator.
    #[error("{name} is in two lists: {first} and {second}")]
    NameInTwoLists {
        /// The name in both.
        name: String,
        /// The first list that has it.
        first: Tier,
        /// The second list that has it.
        second: Tier,
    },
    /// An agent is in neither `normal` nor `workers`.
    #[error("agent {name} is in neither list: add it to `normal` or to `workers`")]
    AgentInNoList {
        /// The agent that no list names.
        name: AgentName,
    },
    /// `[plan] roles` names a role whose task never keeps a plan.
    #[error("the role {role} does not keep a plan: [plan] roles takes solo, member and coordinator")]
    PlanRole {
        /// The role that was refused.
        role: Role,
    },
    /// `[plan] roles` names a role more than once.
    #[error("the role {role} is in [plan] roles more than once")]
    PlanRoleTwice {
        /// The role that is listed twice.
        role: Role,
    },
    /// `[snapshot] keep` is 0.
    #[error("[snapshot] keep is 0: a briefing is built from the newest snapshot of a task, so at least one is kept")]
    SnapshotKeepZero,
    /// `[workers] tries` asks for no try at all.
    #[error("[workers] tries is 0: a request for a worker needs at least one try")]
    WorkersTriesZero,
    /// `[workers] poor_percent` is outside its percentage range.
    #[error("[workers] poor_percent must be from 1 to 100, not {value}")]
    WorkersPoorPercent {
        /// The refused percentage.
        value: u8,
    },
    /// A security checker name has no configured agent or investigator.
    #[error("[security] agents names {name}, which is not configured")]
    SecurityAgentUnknown {
        /// The unconfigured name.
        name: AgentName,
    },
    /// A security checker name appears more than once.
    #[error("[security] agents names {name} more than once")]
    SecurityAgentTwice {
        /// The repeated name.
        name: AgentName,
    },
    /// A security checker is configured outside the investigators table.
    #[error("[security] agents names {name}, which is not an investigator")]
    SecurityAgentNotInvestigator {
        /// The configured agent without investigator membership.
        name: AgentName,
    },
    /// `[supervisors]` is not empty while `[control] require_token` is not `true`.
    #[error("[supervisors] requires `[control] require_token = true`")]
    SupervisorsRequireToken,
    /// `[supervisors]` is not empty while `[sandbox] mode` or a run's `sandbox` is weaker than `full`.
    #[error("[supervisors] requires `[sandbox] mode = \"full\"`, but {key} is \"{mode}\"")]
    SupervisorsRequireFullSandbox {
        /// The key that sets the weaker sandbox mode.
        key: String,
        /// The weaker mode the key sets.
        mode: SandboxMode,
    },
    /// A supervisor has the same name as an agent of `[agents.NAME]`.
    #[error("supervisor {name} is also an agent: a supervisor name must not be an agent name")]
    SupervisorNameIsAgent {
        /// The shared name.
        name: SupervisorName,
    },
    /// A supervisor has the same name as an investigator of `[investigators.NAME]`.
    #[error("supervisor {name} is also an investigator: a supervisor name must not be an investigator name")]
    SupervisorNameIsInvestigator {
        /// The shared name.
        name: SupervisorName,
    },
    /// Strict confinement needs a full sandbox for every configured run identity.
    #[error(
        "[security] level = \"strict\" requires sandbox = \"full\" for agent {name}, but its effective mode is \"{mode}\""
    )]
    StrictRequiresFullSandbox {
        /// The agent or investigator whose effective mode is too weak.
        name: AgentName,
        /// The effective sandbox mode of that agent.
        mode: SandboxMode,
    },
    /// The threat document path is empty.
    #[error("[security] document must not be empty")]
    SecurityDocumentEmpty,
    /// `[replacement] agents` names an agent that has no table in the file.
    #[error("[replacement] agents names {name}, which is not defined in [agents] or [investigators]")]
    ReplacementAgentUnknown {
        /// The name that is not configured.
        name: AgentName,
    },
    /// `[replacement] agents` names the same agent more than once.
    #[error("[replacement] agents names {name} more than once")]
    ReplacementAgentTwice {
        /// The name that is listed twice.
        name: AgentName,
    },
    /// `[replacement] agents` names a `security_only` investigator, which never takes a task over.
    #[error("[replacement] agents names {name}, which is security_only: it never takes a task over")]
    ReplacementSecurityOnly {
        /// The security-only investigator listed.
        name: AgentName,
    },
    /// A `security_only` investigator is not named by a non-empty `[security] agents`, so nothing would ever use it.
    #[error("investigator {name} is security_only, but [security] agents does not name it: it would never be used")]
    SecurityOnlyUnused {
        /// The security-only investigator left out.
        name: InvestigatorName,
    },
    /// A rules file sets a section or key that stays machine-wide.
    #[error("rules/{repo}.toml sets {key}, which is machine-wide")]
    RulesMachineWide {
        /// The repository whose rules file sets it.
        repo: RepoName,
        /// The section and key, such as `[limits] runs_per_agent`.
        key: String,
    },
    /// A `[repo]` key is set in both `agents.toml` and the repository's rules file.
    #[error("rules/{repo}.toml sets {key} in [repo], which [repos.{repo}] of agents.toml also sets")]
    RulesTwice {
        /// The repository whose rules file sets it again.
        repo: RepoName,
        /// The key of `[repo]` that is set in both places.
        key: String,
    },
    /// Two rules files declare the same `[resources.NAME]` with other values; a name means the same device everywhere.
    #[error(
        "[resources.{name}] in rules/{second}.toml differs from rules/{first}.toml: devices, hold_minutes and wait_minutes must agree"
    )]
    ResourcesDiffer {
        /// The resource name that both rules files declare.
        name: CheckName,
        /// The first rules file that declares the resource, in repository order.
        first: RepoName,
        /// The second rules file that declares the resource with other devices.
        second: RepoName,
    },
    /// A rules file's stage check names a token that `[stage_tokens]` of `secrets.toml` does not set.
    #[error(transparent)]
    StageTokenMissing(Box<MissingStageToken>),
    /// A rules file exists for a repository that `agents.toml` does not configure.
    #[error("rules/{repo}.toml names a repository with no [repos.{repo}] table in agents.toml")]
    RulesUnknownRepo {
        /// The repository named by the rules file.
        repo: RepoName,
    },
    /// A rules file is not valid TOML or not a valid subset of `agents.toml`.
    #[error("invalid rules file rules/{repo}.toml")]
    RulesParse {
        /// The repository whose rules file is invalid.
        repo: RepoName,
        /// What the parser or the subset check refused, boxed to keep [`ConfigError`] small.
        #[source]
        source: Box<toml::de::Error>,
    },
    /// A rules file sets a value that configuration validation refuses.
    #[error("invalid rules file rules/{repo}.toml")]
    RulesInvalid {
        /// The repository whose rules file is invalid.
        repo: RepoName,
        /// The validation error caused by the rules file, boxed to keep [`ConfigError`] small.
        #[source]
        source: Box<ConfigError>,
    },
}

impl ConfigError {
    /// The repository whose rules file caused this refusal, or `None` when `agents.toml` itself is refused.
    #[must_use]
    pub fn rules_repo(&self) -> Option<&RepoName> {
        match self {
            Self::RulesMachineWide { repo, .. }
            | Self::RulesTwice { repo, .. }
            | Self::RulesUnknownRepo { repo }
            | Self::RulesParse { repo, .. }
            | Self::RulesInvalid { repo, .. } => Some(repo),
            Self::StageTokenMissing(error) => Some(&error.repo),
            Self::Account(_)
            | Self::Findings(_)
            | Self::Supervision(_)
            | Self::SupervisionAgreement(_)
            | Self::ReviewersUnavailable { .. }
            | Self::ContextPercentAbove { .. }
            | Self::AgentContextZero { .. }
            | Self::AgentOutputZero { .. }
            | Self::AgentOutputAboveContext { .. }
            | Self::InvalidCapability { .. }
            | Self::TooLarge { .. }
            | Self::Parse(_)
            | Self::ResourcesDiffer { .. }
            | Self::UnknownName { .. }
            | Self::DuplicateName { .. }
            | Self::NameInTwoLists { .. }
            | Self::AgentInNoList { .. }
            | Self::PlanRole { .. }
            | Self::PlanRoleTwice { .. }
            | Self::SnapshotKeepZero
            | Self::WorkersTriesZero
            | Self::WorkersPoorPercent { .. }
            | Self::SecurityAgentUnknown { .. }
            | Self::SecurityAgentTwice { .. }
            | Self::SecurityAgentNotInvestigator { .. }
            | Self::SupervisorsRequireToken
            | Self::SupervisorsRequireFullSandbox { .. }
            | Self::SupervisorNameIsAgent { .. }
            | Self::SupervisorNameIsInvestigator { .. }
            | Self::StrictRequiresFullSandbox { .. }
            | Self::SecurityDocumentEmpty
            | Self::ReplacementAgentUnknown { .. }
            | Self::ReplacementAgentTwice { .. }
            | Self::ReplacementSecurityOnly { .. }
            | Self::SecurityOnlyUnused { .. } => None,
        }
    }
}

/// One agent of `[agents.NAME]`: a normal agent or a worker, which of the two the lists of `[tiers]` say.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// The model CLI the agent runs.
    pub cli: CliKind,
    /// The model; without one the CLI runs its default model.
    #[serde(default)]
    pub model: Option<ModelName>,
    /// Extra arguments for the CLI, each one argument.
    #[serde(default)]
    pub args: CliArgs,
    /// The bound in tokens of this agent's session; without it the `[session]` bound applies, `0` switches it off.
    #[serde(default)]
    pub max_context: Option<u64>,
    /// The model's context window in tokens, given to the CLI's configuration where it takes one; without it the CLI
    /// learns no window.
    #[serde(default)]
    pub context: Option<u64>,
    /// The most tokens the model writes in one answer, given next to `context` to a CLI whose configuration requires
    /// it there (opencode); without it that CLI is told the fallback of its own. It takes effect only with `context`.
    #[serde(default)]
    pub output: Option<u64>,
    /// The capabilities the agent declares (e.g. for worker pool matching); empty when none are declared.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The `[accounts.NAME]` the agent runs with; without one the agent runs with the environment of every run.
    #[serde(default)]
    pub account: Option<AccountName>,
    /// The sandbox mode of this agent's runs; without one `[sandbox] mode` applies.
    #[serde(default)]
    pub sandbox: Option<SandboxMode>,
}

/// One investigator of `[investigators.NAME]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvestigatorConfig {
    /// The model CLI the investigator runs.
    pub cli: CliKind,
    /// The model; without one the CLI runs its default model.
    #[serde(default)]
    pub model: Option<ModelName>,
    /// Extra arguments for the CLI, each one argument.
    #[serde(default)]
    pub args: CliArgs,
    /// The bound in tokens of this agent's session; without it the `[session]` bound applies, `0` switches it off.
    #[serde(default)]
    pub max_context: Option<u64>,
    /// The model's context window in tokens, given to the CLI's configuration where it takes one; without it the CLI
    /// learns no window.
    #[serde(default)]
    pub context: Option<u64>,
    /// The most tokens the model writes in one answer, given next to `context` to a CLI whose configuration requires
    /// it there (opencode); without it that CLI is told the fallback of its own. It takes effect only with `context`.
    #[serde(default)]
    pub output: Option<u64>,
    /// The capabilities the agent declares (e.g. for worker pool matching); empty when none are declared.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The `[accounts.NAME]` the agent runs with; without one the agent runs with the environment of every run.
    #[serde(default)]
    pub account: Option<AccountName>,
    /// The sandbox mode of this investigator's runs; without one `[sandbox] mode` applies.
    #[serde(default)]
    pub sandbox: Option<SandboxMode>,
    /// Whether the investigator only checks approved pull requests for security: it never reviews, answers an
    /// investigation, joins or leads a team or takes a task over. `false` (the default) leaves it for every work.
    #[serde(default)]
    pub security_only: bool,
}

/// One repository of `[repos.NAME]`: what the harness needs to know to work on it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawRepoConfig")]
pub struct RepoConfig {
    /// Release files owned by the harness for per-item rounds; absent by default.
    pub release: Option<Release>,
    /// The branch pull requests are made against.
    pub base_branch: BranchName,
    /// The gate: the command that must pass before a pull request is opened, run in the worktree.
    pub gate: CommandLine,
    /// How long the gate may run before it is stopped and counts as failed.
    pub gate_timeout_minutes: Minutes,
    /// What the round checks before its review look at; without the table a round goes straight to review.
    pub checks: Option<Checks>,
    /// Whether the early refusal of a commit that changes a frozen test is on for this repository: the key
    /// `commit_guard` of `[repos.NAME.checks]`, on by default.
    pub commit_guard: CommitGuard,
    /// The directories whose version a round that changes their code must raise by one minor: the key `versioned_dirs`
    /// of `[repos.NAME.checks]`, a list of glob patterns; empty (the default) switches the rule off.
    pub versioned_dirs: PathPatterns,
    /// The checklist a pool worker runs on a round's diff before the review, a path in the repository: the key
    /// `worker_checklist` of `[repos.NAME.checks]`. `None` (the default) switches the checklist off.
    pub worker_checklist: Option<RepoPath>,
    /// How the items of a team of this repository are published: the key `publication` of `[repos.NAME]`, `"integration"`
    /// by default. A team keeps the mode it was created with.
    pub publication: PublicationMode,
    /// How GitHub merges this repository's pull requests; snapshotted by each team.
    pub merge_method: MergeMethod,
    /// The paths left out of the pull request size in addition to `[repos.NAME.checks] test_paths`: the key
    /// `size_exclude` of `[repos.NAME]`, defaulting to the PR-1 patterns.
    pub size_exclude: PathPatterns,
    /// The paths a worker may take from an unmarked plan step: the key `worker_paths` of `[repos.NAME.checks]`; empty
    /// (the default) leaves unmarked steps with their holder.
    pub worker_paths: PathPatterns,
    /// The role rules texts named by `[repo.prompts]` (or `[repos.NAME.prompts]`); absent keys keep the built-in texts.
    pub prompts: RepoPrompts,
    /// The directories of a worktree that the low-disk cleanup removes: the key `build_dirs` of `[repos.NAME]`, each a
    /// relative path with no `..` segment; `["target"]` by default.
    pub build_dirs: Vec<RepoPath>,
    /// The checks of the stages: the table `[repo.stages]` of the repository's rules file; empty when it lists none.
    stages: Stages,
    /// Markdown documents of the repository listed in a supervisor's `wake.md`, read from its clone.
    pub supervisor_documents: Vec<RepoPath>,
}

impl RepoConfig {
    /// The checks of the stages, each list empty when the repository's rules file lists none.
    #[must_use]
    pub const fn stages(&self) -> &Stages {
        &self.stages
    }
}

/// Opt-in ownership of release files for per-item pull requests.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// The release history file updated by the harness at merge time.
    pub whatsnew: crate::repo_path::RepoPath,
    /// The notes fragment an agent writes instead of editing release files.
    pub fragment: crate::repo_path::RepoPath,
    /// Known note tags in their required order.
    pub tags: Vec<String>,
}

/// What `[repos.NAME]` says in the file: [`RepoConfig`] before the switch of the table `checks` is told apart from its
/// lists.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRepoConfig {
    /// See [`RepoConfig::release`].
    #[serde(default)]
    release: Option<Release>,
    /// See [`RepoConfig::base_branch`]; required after the rules overlay.
    #[serde(default)]
    base_branch: Option<BranchName>,
    /// See [`RepoConfig::gate`]; required after the rules overlay.
    #[serde(default)]
    gate: Option<CommandLine>,
    /// See [`RepoConfig::gate_timeout_minutes`].
    #[serde(default = "default_gate_timeout")]
    gate_timeout_minutes: Minutes,
    /// See [`RepoConfig::checks`].
    #[serde(default)]
    checks: Option<RawChecks>,
    /// See [`RepoConfig::publication`].
    #[serde(default)]
    publication: PublicationMode,
    /// See [`RepoConfig::merge_method`].
    #[serde(default)]
    merge_method: MergeMethod,
    /// See [`RepoConfig::prompts`].
    #[serde(default)]
    prompts: RepoPrompts,
    /// See [`RepoConfig::size_exclude`].
    #[serde(default = "default_size_exclude")]
    size_exclude: PathPatterns,
    /// See [`RepoConfig::build_dirs`].
    #[serde(default = "default_build_dirs")]
    build_dirs: Vec<RepoPath>,
    /// See [`RepoConfig::stages`].
    #[serde(default)]
    stages: Stages,
    /// See [`RepoConfig::supervisor_documents`].
    #[serde(default)]
    supervisor_documents: Vec<RepoPath>,
}

/// `[repos.NAME.checks]` as the file has it: the three lists of [`Checks`] and the switch of the early refusal.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawChecks {
    /// See [`Checks::test_paths`].
    test_paths: PathPatterns,
    /// See [`Checks::code_paths`].
    code_paths: PathPatterns,
    /// See [`Checks::protected_paths`].
    protected_paths: PathPatterns,
    /// See [`RepoConfig::commit_guard`].
    commit_guard: CommitGuard,
    /// See [`RepoConfig::versioned_dirs`].
    versioned_dirs: PathPatterns,
    /// See [`RepoConfig::worker_paths`].
    worker_paths: PathPatterns,
    /// See [`RepoConfig::worker_checklist`].
    worker_checklist: Option<RepoPath>,
}

impl Default for RawChecks {
    fn default() -> Self {
        let Checks {
            test_paths,
            code_paths,
            protected_paths,
        } = Checks::default();
        Self {
            test_paths,
            code_paths,
            protected_paths,
            commit_guard: CommitGuard::default(),
            versioned_dirs: PathPatterns::default(),
            worker_paths: PathPatterns::default(),
            worker_checklist: None,
        }
    }
}

/// Why a `[repos.NAME]` table has no [`RepoConfig`]: a key that must be set after the rules overlay is absent.
#[derive(Debug, thiserror::Error)]
#[error("missing field `{key}` in a [repos.NAME] table")]
struct MissingRepoKey {
    /// The required key that is absent.
    key: &'static str,
}

impl TryFrom<RawRepoConfig> for RepoConfig {
    type Error = MissingRepoKey;

    fn try_from(raw: RawRepoConfig) -> Result<Self, Self::Error> {
        let base_branch = raw.base_branch.ok_or(MissingRepoKey { key: "base_branch" })?;
        let gate = raw.gate.ok_or(MissingRepoKey { key: "gate" })?;
        let commit_guard = raw
            .checks
            .as_ref()
            .map_or_else(CommitGuard::default, |checks| checks.commit_guard);
        let versioned_dirs = raw
            .checks
            .as_ref()
            .map_or_else(PathPatterns::default, |checks| checks.versioned_dirs.clone());
        let worker_paths = raw
            .checks
            .as_ref()
            .map_or_else(PathPatterns::default, |checks| checks.worker_paths.clone());
        let worker_checklist = raw.checks.as_ref().and_then(|checks| checks.worker_checklist.clone());
        Ok(Self {
            base_branch,
            release: raw.release,
            gate,
            gate_timeout_minutes: raw.gate_timeout_minutes,
            checks: raw.checks.map(|checks| Checks {
                test_paths: checks.test_paths,
                code_paths: checks.code_paths,
                protected_paths: checks.protected_paths,
            }),
            commit_guard,
            versioned_dirs,
            worker_checklist,
            publication: raw.publication,
            merge_method: raw.merge_method,
            size_exclude: raw.size_exclude,
            worker_paths,
            prompts: raw.prompts,
            build_dirs: raw.build_dirs,
            stages: raw.stages,
            supervisor_documents: raw.supervisor_documents,
        })
    }
}

/// The GitHub merge strategy chosen for new teams of a repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeMethod {
    /// Preserve the branch history with a merge commit (the default).
    #[default]
    Merge,
    /// Combine the pull request into one commit.
    Squash,
}

impl MergeMethod {
    /// Whether this is the default method, omitted from persisted teams for compatibility.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    pub(crate) const fn is_merge(&self) -> bool {
        matches!(self, Self::Merge)
    }
}

/// How the items of a team are published: through the lead's integration branch, or each item on its own branch and pull
/// request. In the file it is the string `"integration"` or `"per-item"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PublicationMode {
    /// Every item is published from the lead's integration branch, in one pull request (the default).
    #[default]
    Integration,
    /// Every item is published from its holder's own branch, as a pull request of its own.
    PerItem,
}

impl PublicationMode {
    /// The environment variable via which the daemon tells a run how the team of that run publishes its items: the
    /// same spelling `publication` has in the configuration file for a team that gives every item its own branch, and
    /// set to nothing else.
    pub const ENVIRONMENT_VARIABLE: &str = "AGENT_PUBLICATION";

    /// The value [`PublicationMode::ENVIRONMENT_VARIABLE`] holds for a team that publishes every item from its own
    /// branch: the same spelling `publication` has in the configuration file for such a team.
    pub const PER_ITEM_VALUE: &str = "per-item";
}

/// Whether the hook of an agent's runs refuses a commit that takes lines out of a test a `RED:` commit froze, outside a
/// `TEST-FIX:` commit. In the file it is a boolean.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "bool")]
pub enum CommitGuard {
    /// It does (the default).
    #[default]
    Enabled,
    /// It does not: every commit is made, and the checks before a review look at it afterwards.
    Disabled,
}

impl From<bool> for CommitGuard {
    fn from(on: bool) -> Self {
        if on { Self::Enabled } else { Self::Disabled }
    }
}

/// `[repos.NAME.checks]`: which paths of a repository are tests, which are production code and which judge a round.
/// The harness knows no repository and no layout: these lists are all it has to tell them apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Checks {
    /// The test files: a round may add lines to them; it changes, removes or renames one only with the human's allowance.
    pub test_paths: PathPatterns,
    /// The production code: a round that changes it has to add lines to a test file.
    pub code_paths: PathPatterns,
    /// The files that judge a round — the gate's scripts, lint and CI configuration, the repository's rules: a round
    /// changes one only with the human's allowance.
    pub protected_paths: PathPatterns,
}

/// The default of [`RepoConfig::gate_timeout_minutes`].
fn default_gate_timeout() -> Minutes {
    Minutes::literal(DEFAULT_GATE_TIMEOUT_MINUTES)
}

/// The PR-1 default path patterns left out of a pull request's size count.
pub const DEFAULT_SIZE_EXCLUDE: &[&str] = &["*Cargo.lock", "*.snap", "**/tests/", "tests.rs", "**/benches/"];

/// Parses the fixed PR-1 default size exclusion patterns.
///
/// # Panics
/// Panics only if the default literals cease to be valid patterns or exceed the pattern count bound.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "fixed default patterns and their count are covered by the defaults test"
)]
pub fn default_size_exclude() -> PathPatterns {
    let patterns = DEFAULT_SIZE_EXCLUDE
        .iter()
        .map(|pattern| pattern.parse())
        .collect::<Result<Vec<_>, _>>()
        .expect("default size exclude patterns are valid literals");
    PathPatterns::try_from(patterns).expect("default size exclude patterns fit the pattern limit")
}

/// The default build directories removed from a worktree when disk space runs short: `["target"]`.
///
/// # Panics
/// Panics only if the fixed literal ceases to be a valid repository path, which the defaults tests check.
#[expect(
    clippy::expect_used,
    reason = "the fixed default literal is a valid repository path, covered by the defaults tests"
)]
#[must_use]
pub fn default_build_dirs() -> Vec<RepoPath> {
    vec![
        "target"
            .parse::<RepoPath>()
            .expect("the default build directory is a relative path without dot segments"),
    ]
}

/// `[binaries]`: the programs the harness runs and the `PATH` of the agents.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Binaries {
    /// Claude Code.
    pub claude: Program,
    /// Codex CLI.
    pub codex: Program,
    /// Antigravity, which runs the Gemini models.
    pub agy: Program,
    /// opencode.
    pub opencode: Program,
    /// The agentbus the agents talk to.
    pub agentbus: Program,
    /// Serena; without it the agents get no Serena server.
    pub serena: Option<Program>,
    /// The directories of the `PATH` the agents run with, in order.
    ///
    /// The directory of the daemon executable is automatically prepended first without duplicating it.
    pub agent_path: Vec<AbsolutePath>,
}

impl Binaries {
    /// The program that runs a model CLI of `kind`.
    #[must_use]
    pub fn program(&self, kind: CliKind) -> &Program {
        match kind {
            CliKind::Claude => &self.claude,
            CliKind::Codex => &self.codex,
            CliKind::Gemini => &self.agy,
            CliKind::Opencode => &self.opencode,
        }
    }
}

impl Default for Binaries {
    fn default() -> Self {
        Self {
            claude: Program::literal("claude"),
            codex: Program::literal("codex"),
            agy: Program::literal("agy"),
            opencode: Program::literal("opencode"),
            agentbus: Program::literal("agentbus"),
            serena: None,
            agent_path: ["/usr/local/bin", "/usr/bin", "/bin"]
                .into_iter()
                .map(AbsolutePath::literal)
                .collect(),
        }
    }
}

/// `[watchdog]`: when a silent run counts as hung.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Watchdog {
    /// Minutes without activity after which a run is killed.
    pub hang_minutes: Minutes,
    /// Hangs in a row without progress after which the task is marked hung.
    pub hang_strikes: NonZeroU32,
    /// Failed ends of one same call in a row after which a run is stopped as hung; zero turns the check off.
    pub loop_failures: u32,
    /// Minutes for which every task of a team may sleep, with work of the team unfinished, before its lead is woken.
    pub asleep_minutes: Minutes,
    /// Minutes a round that waits for nothing (no run going, nobody owes a step) stands before the daemon wakes a member.
    pub nothing_wake_minutes: Minutes,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self {
            hang_minutes: Minutes::literal(DEFAULT_HANG_MINUTES),
            hang_strikes: DEFAULT_HANG_STRIKES,
            loop_failures: DEFAULT_LOOP_FAILURES,
            asleep_minutes: Minutes::literal(DEFAULT_ASLEEP_MINUTES),
            nothing_wake_minutes: Minutes::literal(DEFAULT_NOTHING_WAKE_MINUTES),
        }
    }
}

/// `[limits]`: how a quota or a rate limit pauses a task.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    /// Idle time before a team is removed; zero disables automatic removal.
    pub idle_team_minutes: IdleMinutes,
    /// Replacement budget reserved for automatic team restart support.
    pub idle_team_restarts: u32,
    /// Maximum turns of a single CLI invocation; must be positive.
    pub max_turns: NonZeroU32,
    /// Automatic continuations after consecutive turn-limit endings; zero disables them.
    pub turn_limit_resumes: u32,
    /// The pause of an exhausted quota when the CLI does not say when it resets.
    pub quota_pause_minutes: Minutes,
    /// The pause of a rate limit.
    pub rate_limit_pause_minutes: Minutes,
    /// How many of the last lines of a run's error output are read to recognise a limit.
    pub tail_lines: NonZeroU32,
    /// How many runs a task may be woken for the same unread message before the harness stops waking it for that
    /// message; 0 never wakes a task for a message.
    pub wake_ups_per_message: u32,
    /// How many minutes a member has to answer a share it was given: after one period it is reminded, after two it is
    /// returned to the holder of its item; 0 gives no deadline.
    pub share_answer_minutes: u32,
    /// How many runs an agent that is a normal agent or an investigator may have going at once, over all teams and
    /// solo tasks; 0 is no limit.
    pub runs_per_agent: u32,
    /// How many runs an agent of `[tiers] workers` may have going at once; 0 is no limit.
    pub runs_per_worker: u32,
    /// How many minutes a round may go on without its pull request in review: then the run of the task that works on it
    /// is cut and another agent of `[replacement] agents` takes the task over; 0 turns the rule off.
    pub round_minutes: u32,
    /// Worked minutes per lead holder; zero disables shifts.
    #[serde(deserialize_with = "deserialize_lead_shift_minutes")]
    pub lead_shift_minutes: u32,
    /// Minutes of the current run for which a member's or worker's first run with no round may go on while its team has
    /// an open round; `0` gives no bound.
    pub idle_run_minutes: u32,
    /// Per-run memory limit in MiB (`memory.max`, swap off when set); `0` means no limit.
    #[serde(deserialize_with = "deserialize_run_memory_max_mib")]
    pub run_memory_max_mib: u64,
    /// Per-run CPU limit in percent of one CPU (`cpu.max`, `100` = one CPU); `0` means no limit.
    #[serde(deserialize_with = "deserialize_run_cpu_percent")]
    pub run_cpu_percent: u64,
    /// Per-run process and thread limit (`pids.max`); `0` means no limit.
    pub run_tasks_max: u64,
}

/// Validate the configured shift duration while retaining zero as disabled.
fn deserialize_lead_shift_minutes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let minutes = u32::deserialize(deserializer)?;
    if minutes > 1440 {
        return Err(serde::de::Error::custom(
            "limits.lead_shift_minutes must be between 0 and 1440",
        ));
    }
    Ok(minutes)
}

/// Rejects `limits.run_memory_max_mib` values that overflow `memory.max` byte conversion.
fn deserialize_run_memory_max_mib<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let mib = u64::deserialize(deserializer)?;
    let limits = crate::cgroup::RunLimits {
        memory_max_mib: mib,
        ..Default::default()
    };
    limits.limit_files().map_err(serde::de::Error::custom)?;
    Ok(mib)
}

/// Rejects `limits.run_cpu_percent` values that overflow `cpu.max` microsecond conversion.
fn deserialize_run_cpu_percent<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let percent = u64::deserialize(deserializer)?;
    let limits = crate::cgroup::RunLimits {
        cpu_percent: percent,
        ..Default::default()
    };
    limits.limit_files().map_err(serde::de::Error::custom)?;
    Ok(percent)
}

impl Limits {
    /// The share answer period: the minutes a member has to answer a share, or `None` when `share_answer_minutes` is 0
    /// and shares have no deadline.
    #[must_use]
    pub fn share_answer_period(&self) -> Option<Minutes> {
        NonZeroU32::new(self.share_answer_minutes).map(Minutes::literal)
    }

    /// Per-run cgroup resource limits built from `run_*` keys.
    #[must_use]
    pub const fn run_limits(&self) -> crate::cgroup::RunLimits {
        crate::cgroup::RunLimits {
            memory_max_mib: self.run_memory_max_mib,
            cpu_percent: self.run_cpu_percent,
            tasks_max: self.run_tasks_max,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle_team_minutes: IdleMinutes::from(120),
            idle_team_restarts: 1,
            max_turns: DEFAULT_MAX_TURNS,
            turn_limit_resumes: DEFAULT_TURN_LIMIT_RESUMES,
            quota_pause_minutes: Minutes::literal(DEFAULT_QUOTA_PAUSE_MINUTES),
            rate_limit_pause_minutes: Minutes::literal(DEFAULT_RATE_LIMIT_PAUSE_MINUTES),
            tail_lines: DEFAULT_TAIL_LINES,
            wake_ups_per_message: DEFAULT_WAKE_UPS_PER_MESSAGE,
            share_answer_minutes: DEFAULT_SHARE_ANSWER_MINUTES,
            runs_per_agent: DEFAULT_RUNS_PER_AGENT,
            runs_per_worker: DEFAULT_RUNS_PER_WORKER,
            round_minutes: DEFAULT_ROUND_MINUTES,
            lead_shift_minutes: 0,
            idle_run_minutes: DEFAULT_IDLE_RUN_MINUTES,
            run_memory_max_mib: 0,
            run_cpu_percent: 0,
            run_tasks_max: 0,
        }
    }
}

/// `[disk]`: free space thresholds for releasing build directories and preventing new runs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Disk {
    /// Free space in gigabytes below which reviewer target/ is cleaned up and a warning is issued.
    pub low_free_gb: u64,
    /// Free space in gigabytes below which new runs are not started.
    pub min_free_gb: u64,
    /// Whether the daemon frees disk space itself below `low_free_gb`; `false` preserves the existing behaviour
    /// (the low-space warning, reviewer build-directory cleanup and minimum-space launch guards).
    pub reclaim: bool,
}

/// Default free space threshold in gigabytes for low-space warnings and reviewer target cleanup.
const DEFAULT_LOW_FREE_GB: u64 = 100;

/// Default free space threshold in gigabytes for refusing new runs.
const DEFAULT_MIN_FREE_GB: u64 = 20;

/// Default for [`Disk::reclaim`]: the daemon frees disk space below `low_free_gb` itself.
const DEFAULT_RECLAIM: bool = true;

impl Default for Disk {
    fn default() -> Self {
        Self {
            low_free_gb: DEFAULT_LOW_FREE_GB,
            min_free_gb: DEFAULT_MIN_FREE_GB,
            reclaim: DEFAULT_RECLAIM,
        }
    }
}

/// `[snapshot]`: when a snapshot of a worktree is logged as large. A snapshot is never refused for its size.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Snapshot {
    /// Size in megabytes above which a snapshot is still taken, and logged with a warning that says its size.
    pub warn_mb: u64,
    /// How many numbered snapshots of a task the daemon keeps in a round; the older ones are removed. Never 0.
    pub keep: u32,
}

/// Default size in megabytes above which a snapshot is logged with a warning.
const DEFAULT_SNAPSHOT_WARN_MB: u64 = 200;

/// Default number of snapshots of a task kept in a round.
const DEFAULT_SNAPSHOT_KEEP: u32 = 3;

impl Snapshot {
    /// How many of the newest snapshots of a task stay in a round. Reading the configuration refuses a `keep` of 0, so the
    /// fallback to one, for a value built in code, is never met in a running daemon: a briefing needs the newest snapshot.
    #[must_use]
    pub fn keep_newest(&self) -> NonZeroU32 {
        NonZeroU32::new(self.keep).unwrap_or(NonZeroU32::MIN)
    }
}

impl Default for Snapshot {
    /// The default warning size: 200 megabytes.
    fn default() -> Self {
        Self {
            warn_mb: DEFAULT_SNAPSHOT_WARN_MB,
            keep: DEFAULT_SNAPSHOT_KEEP,
        }
    }
}

/// Default number of times publication is tried before the lead is told.
const DEFAULT_PUBLISH_TRIES: u32 = 3;

/// `[publish]`: what the harness does when a branch cannot be published.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Publish {
    /// How many times publication is tried before the lead is told once, and after that the human is asked.
    pub tries: u32,
}

impl Default for Publish {
    /// The default: three tries before the lead is told.
    fn default() -> Self {
        Self {
            tries: DEFAULT_PUBLISH_TRIES,
        }
    }
}

/// Default number of lead passes per round on a merge conflict.
const DEFAULT_CONFLICT_PASSES: u32 = 3;

/// `[merge]`: what the harness does when GitHub refuses to merge an approved pull request for a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Merge {
    /// Passes the lead may spend, per round, on merging the base into its branch after a conflict; zero keeps the
    /// behaviour before the passes existed: the human is told.
    pub conflict_passes: u32,
    /// Whether spent lead passes are followed by an investigation and one final lead pass.
    pub investigator_pass: bool,
}

impl Default for Merge {
    /// The default: three lead passes per round, as the item of the merge conflicts asks.
    fn default() -> Self {
        Self {
            conflict_passes: DEFAULT_CONFLICT_PASSES,
            investigator_pass: true,
        }
    }
}

/// `[review]`: what happens to a round that the checks or the reviewers send back.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Review {
    /// Whether a blocker may receive one independent second opinion.
    allow_second_opinion_on_blocker: bool,
    /// Explicit pass size; absent settings retain the legacy default and validation at team creation.
    min_first_full_reviews: Option<ReviewCount>,
    /// How many times "changes requested" goes back to the team before the human is asked; 0 asks at once.
    pub fix_passes: u32,
    /// How many times the checks before a review send the round back to the team before the human is asked; 0 asks
    /// at once.
    pub check_passes: u32,
    /// Minutes a reviewer may be paused, with its review still to come, before another investigator takes the review.
    pub replace_after_minutes: Minutes,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            allow_second_opinion_on_blocker: true,
            min_first_full_reviews: None,
            fix_passes: DEFAULT_FIX_PASSES,
            check_passes: DEFAULT_CHECK_PASSES,
            replace_after_minutes: Minutes::literal(DEFAULT_REPLACE_AFTER_MINUTES),
        }
    }
}

impl Review {
    /// The number of full reviews requested for each pass of a newly opened pull request.
    #[must_use]
    pub fn min_first_full_reviews(&self) -> ReviewCount {
        self.min_first_full_reviews.unwrap_or_default()
    }

    /// Whether a blocker may receive one independent second opinion.
    #[must_use]
    pub fn second_opinion(&self) -> OpinionPermission {
        if self.allow_second_opinion_on_blocker {
            OpinionPermission::Enabled
        } else {
            OpinionPermission::Disabled
        }
    }

    /// Checks that an explicit full-review requirement fits `investigators`; files predating this key keep loading. A
    /// `security_only` investigator reviews nothing, so it does not count.
    fn check_roster(&self, investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>) -> Result<(), ConfigError> {
        let investigators = investigators
            .values()
            .filter(|investigator| !investigator.security_only)
            .count();
        if let Some(required) = self.min_first_full_reviews
            && required.get() > investigators
        {
            return Err(ConfigError::ReviewersUnavailable {
                required: required.get(),
                configured: investigators,
            });
        }
        Ok(())
    }
}

/// `[plan]`: which roles keep a plan of their task, and how often a run that ends done against it goes back.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Plan {
    /// The roles whose runs are sent back for their task's plan, in the order the file gives them.
    roles: Vec<Role>,
    /// How many times a task's runs go back for its plan before the human is asked; `0` never sends a run back.
    bounces: u32,
    /// Timeout in seconds for command checks; `0` disables command check execution.
    check_seconds: u64,
    /// Prefixes of commands refused as step checks (e.g. `agent gate`, `make gate`).
    check_refuse: Vec<String>,
}

impl Plan {
    /// The roles whose runs are sent back for their task's plan, in the order the file gives them: only [`Role::Solo`],
    /// [`Role::Member`] and [`Role::Coordinator`], each once, and read through a configuration.
    #[must_use]
    pub fn roles(&self) -> &[Role] {
        &self.roles
    }

    /// How many times a task's runs go back for its plan before the human is asked; `0` never sends a run back.
    #[must_use]
    pub const fn bounces(&self) -> u32 {
        self.bounces
    }

    /// Timeout in seconds for command checks; `0` disables command check execution.
    #[must_use]
    pub const fn check_seconds(&self) -> u64 {
        self.check_seconds
    }

    /// Prefixes of commands refused as step checks (e.g. `agent gate`, `make gate`).
    #[must_use]
    pub fn check_refuse(&self) -> &[String] {
        &self.check_refuse
    }
}

/// `[workers]`: what the harness does with the result of a worker that served a request. It is built only from a
/// loaded configuration, after `tries = 0` and percentages outside `1..=100` are refused: it cannot be deserialized directly.
///
/// ```compile_fail,E0277
/// let _: agent_core::config::WorkerSettings = serde_json::from_str(r#"{"tries":0}"#).unwrap();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSettings {
    /// How many tries a request gets, its first try included; `1` never gives it to a second worker.
    tries: u32,
    /// How long a worker's run may last, in seconds; `0` has no limit.
    seconds: u64,
    /// How long a request waits for a free worker before it is returned to its requester, in seconds; `0` has no limit.
    wait_seconds: u64,
    /// Maximum unfinished automatically assigned steps per task; zero disables assignment.
    steps_per_task: u32,
    /// Minutes before an unassigned step returns to its holder; zero disables the deadline.
    step_wait_minutes: u64,
    /// Whether a failed gate that ended after its member's or coordinator's run is given to a worker to read.
    gate_triage: bool,
    /// Minutes publication of a round waits for the worker's checklist report; zero means the checklist is not waited for.
    checklist_minutes: u32,
    /// Number of latest judged results per worker; zero disables judgement.
    judge_last: u32,
    /// Percentage of bad results that makes a worker served last; from 1 through 100.
    poor_percent: u8,
}

impl WorkerSettings {
    /// How many latest judged results to consider; zero disables judgement.
    #[must_use]
    pub const fn judge_last(&self) -> u32 {
        self.judge_last
    }

    /// Percentage of bad results at which a worker is served last.
    #[must_use]
    pub const fn poor_percent(&self) -> u8 {
        self.poor_percent
    }

    /// Whether a worker reads the log of a failed gate that ended after its member's run and reports the failures; `false`
    /// keeps the holder's own reading of the log.
    #[must_use]
    pub const fn gate_triage(&self) -> bool {
        self.gate_triage
    }

    /// Minutes publication of a round waits for the worker's checklist report before it goes on without it; `0` does not
    /// wait, which is the same as no checklist.
    #[must_use]
    pub const fn checklist_minutes(&self) -> u32 {
        self.checklist_minutes
    }

    /// Maximum automatically assigned unfinished steps of one holder's task; `0` disables assignment.
    #[must_use]
    pub const fn steps_per_task(&self) -> u32 {
        self.steps_per_task
    }

    /// Minutes waiting for a free worker before a step returns to its holder; `0` disables this deadline.
    #[must_use]
    pub const fn step_wait_minutes(&self) -> u64 {
        self.step_wait_minutes
    }

    /// How many tries a request gets, its first try included; `1` never gives it to a second worker.
    #[must_use]
    pub const fn tries(&self) -> u32 {
        self.tries
    }

    /// How long a worker's run may last, in seconds; `0` has no limit.
    #[must_use]
    pub const fn seconds(&self) -> u64 {
        self.seconds
    }

    /// How long a request waits for a free worker before it is returned to its requester, in seconds; `0` has no limit.
    #[must_use]
    pub const fn wait_seconds(&self) -> u64 {
        self.wait_seconds
    }
}

impl Default for WorkerSettings {
    fn default() -> Self {
        Self {
            tries: DEFAULT_WORKERS_TRIES,
            seconds: 0,
            wait_seconds: DEFAULT_WORKERS_WAIT_SECONDS,
            steps_per_task: DEFAULT_WORKERS_STEPS_PER_TASK,
            step_wait_minutes: DEFAULT_WORKERS_STEP_WAIT_MINUTES,
            gate_triage: false,
            checklist_minutes: DEFAULT_WORKERS_CHECKLIST_MINUTES,
            judge_last: DEFAULT_WORKERS_JUDGE_LAST,
            poor_percent: DEFAULT_WORKERS_POOR_PERCENT,
        }
    }
}

/// `[workers]` as the file spells it, before [`check_workers`] checks tries and the bad-result percentage.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawWorkerSettings {
    /// See [`WorkerSettings::tries`]; not checked yet.
    tries: u32,
    /// See [`WorkerSettings::seconds`].
    seconds: u64,
    /// See [`WorkerSettings::wait_seconds`].
    wait_seconds: u64,
    /// Maximum unfinished automatically assigned steps per task; zero disables assignment.
    steps_per_task: u32,
    /// Minutes before an unassigned step returns to its holder; zero disables the deadline.
    step_wait_minutes: u64,
    /// See [`WorkerSettings::gate_triage`]; `false` when the key is absent.
    gate_triage: bool,
    /// See [`WorkerSettings::checklist_minutes`].
    checklist_minutes: u32,
    /// Number of latest judged results per worker; zero disables judgement.
    judge_last: u32,
    /// Percentage of bad results that makes a worker served last; from 1 through 100.
    poor_percent: u8,
}

impl Default for RawWorkerSettings {
    fn default() -> Self {
        let defaults = WorkerSettings::default();
        Self {
            tries: defaults.tries,
            seconds: defaults.seconds,
            wait_seconds: defaults.wait_seconds,
            steps_per_task: defaults.steps_per_task,
            step_wait_minutes: defaults.step_wait_minutes,
            gate_triage: defaults.gate_triage,
            checklist_minutes: defaults.checklist_minutes,
            judge_last: defaults.judge_last,
            poor_percent: defaults.poor_percent,
        }
    }
}

/// Number of latest judged results per worker by default.
const DEFAULT_WORKERS_JUDGE_LAST: u32 = 10;

/// Default percentage of bad results at which a worker is served last.
const DEFAULT_WORKERS_POOR_PERCENT: u8 = 50;

/// How many tries a request for a worker gets, by default.
const DEFAULT_WORKERS_TRIES: u32 = 2;

/// How long a request waits for a free worker before it is returned to its requester, by default: ten minutes.
const DEFAULT_WORKERS_WAIT_SECONDS: u64 = 600;

/// Maximum automatically assigned unfinished steps per task by default.
const DEFAULT_WORKERS_STEPS_PER_TASK: u32 = 2;

/// Default wait for a worker before a step returns to its holder, in minutes.
const DEFAULT_WORKERS_STEP_WAIT_MINUTES: u64 = 30;

/// Default time publication of a round waits for the worker's checklist report, in minutes.
const DEFAULT_WORKERS_CHECKLIST_MINUTES: u32 = 15;

/// How many times a task's runs go back for its plan before the human is asked, by default.
const DEFAULT_PLAN_BOUNCES: u32 = 3;

/// Default timeout in seconds for command checks.
const DEFAULT_PLAN_CHECK_SECONDS: u64 = 120;

fn default_plan_check_refuse() -> Vec<String> {
    vec!["agent gate".to_owned(), "make gate".to_owned()]
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            roles: vec![Role::Solo, Role::Member, Role::Coordinator],
            bounces: DEFAULT_PLAN_BOUNCES,
            check_seconds: DEFAULT_PLAN_CHECK_SECONDS,
            check_refuse: default_plan_check_refuse(),
        }
    }
}

/// `[git]`: who the commits of the agents are by.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GitIdentity {
    /// The name of the author and committer.
    pub name: NameTemplate,
    /// The e-mail of the author and committer; never the human's own unless the human writes it here.
    pub email: NameTemplate,
    /// The SSH private key that signs the commits; without one they are unsigned.
    pub signing_key: Option<AbsolutePath>,
}

impl Default for GitIdentity {
    fn default() -> Self {
        Self {
            name: NameTemplate::literal("{agent} (team-agents)"),
            email: NameTemplate::literal("{agent}@team-agents.invalid"),
            signing_key: None,
        }
    }
}

/// GitHub credentials given to agent runs and command checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentAccess {
    /// Keep the configured and inherited credentials, for existing installations.
    #[default]
    Inherit,
    /// Give runs only the separate read-only token.
    Read,
    /// Remove tokens and disable credential helpers.
    None,
}

/// Why the GitHub access policy cannot be used with the configured secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("[github] agent_access = \"read\" requires github_read_token in secrets.toml")]
pub struct GithubAccessError;

/// `[github]`: whose words on GitHub the agents may take as instructions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Github {
    /// Credentials available to agent runs; inheritance preserves the old behavior.
    pub agent_access: AgentAccess,
    /// The accounts whose comments and reviews are read; text by any other account is data.
    pub trusted_accounts: Vec<GithubLogin>,
    /// The address of the GitHub API; the public one when there is none.
    pub api_base: Option<ApiUrl>,
}

impl Github {
    /// Checks the separate credential required by read access.
    ///
    /// # Errors
    /// [`GithubAccessError`] if read access has no `github_read_token`.
    pub fn check_secrets(&self, secrets: &Secrets) -> Result<(), GithubAccessError> {
        if self.agent_access == AgentAccess::Read && secrets.github_read_token().is_none() {
            return Err(GithubAccessError);
        }
        Ok(())
    }
}

/// `[notifications]`: how the human is told.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Notifications {
    /// The command run with the path of a notification file as its last argument; without it the files are all.
    pub command: Option<CommandLine>,
    /// Where the notification files are written; without it, `notifications/` in the harness's home.
    pub directory: Option<AbsolutePath>,
}

/// How a new questions file is opened for the human.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<OpenQuestions>)]
pub enum OpenQuestions {
    /// The file is not opened; the notification names it.
    #[default]
    Off,
    /// The file is opened in the VS Code window connected to the host (Remote-SSH), if there is one.
    Vscode,
}

impl Keyword for OpenQuestions {
    const WHAT: &'static str = "way to open questions";
}

impl TryFrom<String> for OpenQuestions {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// `[questions]`: how the questions of the agents reach the human.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Questions {
    /// How a new questions file is opened.
    pub open: OpenQuestions,
    /// The directories of the VS Code servers searched for their remote command; without any, the usual ones in the
    /// home directory of the user the daemon runs as.
    pub vscode_server_dirs: Vec<AbsolutePath>,
    /// The editor `agent answer` starts, a program and its arguments: the questions file is its last argument.
    /// Without it `$VISUAL`, then `$EDITOR`.
    pub editor: Option<CommandLine>,
}

/// `[history]`: whether the daemon records what happened, and the longest text it keeps in one field.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct History {
    /// Days to keep closed rounds; zero keeps all history (the default).
    pub keep_days: u32,
    /// Whether the daemon writes the history (`history.db` in the home).
    pub enabled: bool,
    /// The longest text of one field, in bytes: a longer one is cut at a character boundary and marked cut.
    pub max_text_bytes: MaxTextBytes,
}

impl Default for History {
    fn default() -> Self {
        Self {
            keep_days: 0,
            enabled: true,
            max_text_bytes: MaxTextBytes::default(),
        }
    }
}

/// `[log]`: which of the daemon's own log events are kept in `history.db` and printed to standard error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Log {
    /// Days to keep logs without a round; zero keeps all (the default).
    pub keep_days: u32,
    /// The lowest level kept: `error`, `warn`, `info` (default), or `debug`.
    pub level: LogLevel,
    /// Bytes retained from each call output.
    #[serde(deserialize_with = "call_output_bytes")]
    call_output_bytes: u32,
    /// Days retained for call rows.
    #[serde(deserialize_with = "calls_keep_days")]
    calls_keep_days: u32,
}

impl Log {
    /// Bytes retained from each outside-call output.
    #[must_use]
    pub const fn call_output_bytes(&self) -> u32 {
        self.call_output_bytes
    }
    /// Days retained for outside-call rows.
    #[must_use]
    pub const fn calls_keep_days(&self) -> u32 {
        self.calls_keep_days
    }
}

impl Default for Log {
    fn default() -> Self {
        Self {
            keep_days: 0,
            level: LogLevel::default(),
            call_output_bytes: 4096,
            calls_keep_days: 14,
        }
    }
}

/// Parses the byte bound once, before a `Log` can be constructed.
fn call_output_bytes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let value = u32::deserialize(deserializer)?;
    if value > 65536 {
        return Err(serde::de::Error::custom("[log] call_output_bytes must be 0–65536"));
    }
    Ok(value)
}

/// Parses the retention bound once, before a `Log` can be constructed.
fn calls_keep_days<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let value = u32::deserialize(deserializer)?;
    if !(1..=365).contains(&value) {
        return Err(serde::de::Error::custom("[log] calls_keep_days must be 1–365"));
    }
    Ok(value)
}

/// `[web]`: the dashboard's listening address and who may open it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Web {
    /// The loopback address the dashboard listens on.
    pub listen: LoopbackAddr,
    /// The Tailscale logins let in through `tailscale serve`; with none, nobody is.
    pub allowed_logins: Vec<TailscaleLogin>,
    /// The Tailscale tags whose devices are let in through `tailscale serve`: the device of the request's
    /// `X-Forwarded-For` address, as the local tailscaled names it, must carry one of them. With none, only
    /// `allowed_logins` are.
    pub allowed_tags: Vec<TailscaleTag>,
}

/// The validated contents of `agents.toml`.
///
/// Made only by [`Config::from_toml_str`], so every value is valid and the lists are consistent: each name in
/// `normal` and `workers` has a `[agents.NAME]` table, no list names an agent twice, no agent is in both lists or
/// in neither, no name is both an agent and an investigator, no supervisor shares a name with an agent or an
/// investigator, and a non-empty `[supervisors]` requires `[control] require_token = true` and a `full` sandbox
/// for every run. `Config::default()` is what an empty file gives.
///
/// ```
/// # fn main() -> Result<(), agent_core::config::ConfigError> {
/// let text = "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n";
/// let config = agent_core::config::Config::from_toml_str(text)?;
/// assert_eq!(config.normal_agents().len(), 1);
/// # Ok(())
/// # }
/// ```
///
/// The only way to a value with agents is through that check:
///
/// ```compile_fail
/// let config = agent_core::config::Config { language: Default::default() };
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The language of the texts only the human reads.
    language: Language,
    /// Every normal agent and worker, by name.
    agents: BTreeMap<AgentName, AgentConfig>,
    /// The normal agents, in the order of the list.
    normal: Vec<AgentName>,
    /// The workers, in the order of the list, which is the order of delegation.
    workers: Vec<AgentName>,
    /// The investigators, by name.
    investigators: BTreeMap<InvestigatorName, InvestigatorConfig>,
    /// The supervisors, by name; empty in a file without `[supervisors]`.
    supervisors: BTreeMap<SupervisorName, SupervisorConfig>,
    /// Supervisor names in their declaration order, independent of the lookup map.
    supervisor_order: Vec<SupervisorName>,
    /// The accounts, by name.
    accounts: BTreeMap<AccountName, Account>,
    /// The programs.
    binaries: Binaries,
    /// Cargo cache policy for managed processes.
    build: Build,
    /// The hang watchdog.
    watchdog: Watchdog,
    /// The limit pauses.
    limits: Limits,
    /// Timeout for investigation answers.
    investigations: Investigations,
    /// The free space thresholds.
    disk: Disk,
    /// The snapshots of worktrees.
    snapshot: Snapshot,
    /// What a restart of the daemon does with the runs it cut.
    restart: Restart,
    /// The bound on a session's context for an agent without its own.
    session: Session,
    /// The publication tries and notifications.
    publish: Publish,
    /// The merges refused for a conflict.
    merge: Merge,
    /// The review fix passes.
    review: Review,
    /// Optional security review policy.
    security: Security,
    /// The identity of the agents' commits.
    git: GitIdentity,
    /// The trusted GitHub accounts.
    github: Github,
    /// The notifications.
    notifications: Notifications,
    /// The questions.
    questions: Questions,
    /// The plans of tasks.
    plan: Plan,
    /// What the harness does with the result of a worker.
    worker_settings: WorkerSettings,
    /// The replacement of a task whose session went bad.
    replacement: Replacement,
    /// Split approval policy, defaulted for older configurations.
    split: split::Settings,
    /// The history.
    history: History,
    /// The daemon's own log.
    log: Log,
    /// The dashboard.
    web: Web,
    /// The repositories, by name.
    repos: BTreeMap<RepoName, RepoConfig>,
    /// The reminder for a run with Serena.
    serena: SerenaSettings,
    /// The reminder to commit uncommitted work.
    commit_reminder: CommitReminder,
    /// Validated findings limits for run messages.
    findings: Findings,
    /// Validated limits of the supervisors' room.
    supervision: SupervisionSettings,
    /// The `[sandbox]` section: default mode and extra allowed paths.
    sandbox: Sandbox,
    /// Isolation and cache policy for commit verification.
    verify: Verify,
    /// The `[control]` section: whether the owner's token is required of the command line and the dashboard.
    control: Control,
    /// The effective configurations attached by the runtime settings to the global configuration; derived metadata,
    /// not part of the configuration value.
    repository_configs: RepositoryConfigs,
}

/// Effective configurations attached to a global [`Config`] by the runtime settings, compared equal so that attached
/// metadata does not change the equality of configuration values.
#[derive(Clone, Default)]
struct RepositoryConfigs(BTreeMap<RepoName, Config>, bool);

impl PartialEq for RepositoryConfigs {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for RepositoryConfigs {}

impl std::fmt::Debug for RepositoryConfigs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositoryConfigs")
            .field("repositories", &self.0.keys().collect::<Vec<_>>())
            .field("has_resources", &self.1)
            .finish()
    }
}

/// The fewest searches of code without Serena that bring a reminder, by default.
const DEFAULT_REMIND_AFTER: u64 = crate::serena::DEFAULT_REMIND_AFTER;

/// `[serena]`: the reminder for a run with Serena that searches code without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SerenaSettings {
    /// The count of searches at which a run is reminded; zero turns the reminder off.
    remind_after: u64,
}

impl Default for SerenaSettings {
    fn default() -> Self {
        Self {
            remind_after: DEFAULT_REMIND_AFTER,
        }
    }
}

impl SerenaSettings {
    /// The count at which a run is reminded; zero turns the reminder off.
    #[must_use]
    pub const fn remind_after(&self) -> u64 {
        self.remind_after
    }

    /// The reminder it sets, or `None` when it turns the reminder off.
    #[must_use]
    pub fn reminder(&self) -> Option<RemindAfter> {
        RemindAfter::new(self.remind_after).ok()
    }
}

/// The reminder of `config`: the count at which a run with Serena is reminded, or `None` when the reminder is off.
#[must_use]
pub fn remind_after(config: &Config) -> Option<crate::serena::RemindAfter> {
    config.serena().reminder()
}

/// The contents of `[tiers]`: which agents are normal and which are workers.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawTiers {
    /// The normal agents.
    normal: Vec<AgentName>,
    /// The workers, in the order of delegation.
    workers: Vec<AgentName>,
}

/// What the file says, before its lists are checked against its agents: every value is valid, but the lists need
/// not fit the agents.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    /// See [`Config::language`].
    #[serde(default)]
    language: Language,
    /// The `[agents.NAME]` tables.
    #[serde(default)]
    agents: BTreeMap<AgentName, AgentConfig>,
    /// The `[investigators.NAME]` tables.
    #[serde(default)]
    investigators: BTreeMap<InvestigatorName, InvestigatorConfig>,
    /// The `[supervisors.NAME]` tables.
    #[serde(default)]
    supervisors: BTreeMap<SupervisorName, SupervisorConfig>,
    /// The `[accounts.NAME]` tables.
    #[serde(default)]
    accounts: BTreeMap<AccountName, accounts::RawAccount>,
    /// The `[tiers]` table.
    #[serde(default)]
    tiers: RawTiers,
    /// See [`Config::binaries`].
    #[serde(default)]
    binaries: Binaries,
    /// See [`Config::build`].
    #[serde(default)]
    build: Build,
    /// See [`Config::watchdog`].
    #[serde(default)]
    watchdog: Watchdog,
    /// See [`Config::limits`].
    #[serde(default)]
    limits: Limits,
    /// Investigation timeout policy, defaulted for older configurations.
    #[serde(default)]
    investigations: Investigations,
    /// See [`Config::disk`].
    #[serde(default)]
    disk: Disk,
    /// See [`Config::snapshot`].
    #[serde(default)]
    snapshot: Snapshot,
    /// See [`Config::restart`].
    #[serde(default)]
    restart: Restart,
    /// See [`Config::session`].
    #[serde(default)]
    session: Session,
    /// See [`Config::publish`].
    #[serde(default)]
    publish: Publish,
    /// See [`Config::merge`].
    #[serde(default)]
    merge: Merge,
    /// See [`Config::review`].
    #[serde(default)]
    review: Review,
    /// Optional security review policy, defaulted for older configurations.
    #[serde(default)]
    security: Security,
    /// See [`Config::git`].
    #[serde(default)]
    git: GitIdentity,
    /// See [`Config::github`].
    #[serde(default)]
    github: Github,
    /// See [`Config::notifications`].
    #[serde(default)]
    notifications: Notifications,
    /// See [`Config::questions`].
    #[serde(default)]
    questions: Questions,
    /// See [`Config::workers`].
    #[serde(default)]
    workers: RawWorkerSettings,
    /// See [`Config::plan`].
    #[serde(default)]
    plan: Plan,
    /// See [`Config::replacement`].
    #[serde(default)]
    replacement: Replacement,
    /// Split approval policy, defaulted for older configurations.
    #[serde(default)]
    split: split::Settings,
    /// See [`Config::history`].
    #[serde(default)]
    history: History,
    /// See [`Config::log`].
    #[serde(default)]
    log: Log,
    /// See [`Config::web`].
    #[serde(default)]
    web: Web,
    /// The `[repos.NAME]` tables, before the keys required after the rules overlay are checked.
    #[serde(default)]
    repos: BTreeMap<RepoName, RawRepoConfig>,
    /// See [`Config::serena`].
    #[serde(default)]
    serena: SerenaSettings,
    /// See [`Config::commit_reminder`].
    #[serde(default)]
    commit_reminder: CommitReminder,
    /// Unchecked findings limits; absent tables keep their defaults.
    #[serde(default)]
    findings: findings::RawFindings,
    /// Unchecked supervision limits; absent tables keep their defaults.
    #[serde(default)]
    supervision: supervision::RawSupervision,
    /// See [`Config::sandbox`].
    #[serde(default)]
    sandbox: Sandbox,
    /// Isolation and cache policy for commit verification.
    #[serde(default)]
    verify: Verify,
    /// See [`Config::control`].
    #[serde(default)]
    control: Control,
}

impl RawConfig {
    /// Checks the lists against the agents and the investigators; the first rule broken is the error. Checked in
    /// this order: `normal`, then `workers`, name by name, for a name that is no agent or is listed twice; a name in
    /// both lists; an agent in no list; a name that is both an agent and an investigator.
    fn validate(self) -> Result<Config, ConfigError> {
        let Self {
            language,
            agents,
            investigators,
            supervisors,
            accounts,
            tiers: RawTiers {
                normal,
                workers: worker_names,
            },
            binaries,
            build,
            watchdog,
            limits,
            investigations,
            disk,
            snapshot,
            restart,
            session,
            publish,
            merge,
            review,
            security,
            git,
            github,
            notifications,
            questions,
            plan,
            workers: worker_settings,
            replacement,
            split,
            history,
            log,
            serena,
            commit_reminder,
            findings,
            supervision,
            sandbox,
            verify,
            control,
            web,
            repos,
        } = self;
        let repos = check_repos(repos)?;
        check_plan(&plan)?;
        commit_reminder.check()?;
        check_snapshot(&snapshot)?;
        let worker_settings = check_workers(worker_settings)?;
        replacement::check(replacement.agents(), &agents, &investigators)?;
        security.check_agents(&agents, &investigators, replacement.agents())?;
        security.check_level(&agents, &investigators, &sandbox)?;
        check_tiers(&normal, &worker_names, &agents, &investigators)?;
        supervisor::check(&supervisors, &agents, &investigators, &sandbox, control)?;
        // The key is checked after the lists, so that the first thing a file is refused for is a list that does not
        // fit its agents; no file written before these keys had them, so no existing configuration is refused.
        check_agent_keys(&agents, &investigators, &supervisors)?;
        let accounts = accounts::check(accounts, &agents, &investigators, &supervisors)?;
        review.check_roster(&investigators)?;
        Ok(Config {
            language,
            agents,
            normal,
            workers: worker_names,
            investigators,
            supervisors,
            supervisor_order: Vec::new(),
            accounts,
            binaries,
            build,
            watchdog,
            limits,
            investigations,
            disk,
            snapshot,
            restart,
            session,
            publish,
            merge,
            review,
            security,
            git,
            github,
            notifications,
            questions,
            plan,
            worker_settings,
            replacement,
            split,
            history,
            log,
            serena,
            commit_reminder,
            findings: findings.validate()?,
            supervision: supervision.validate()?,
            sandbox,
            verify,
            control,
            web,
            repos,
            repository_configs: RepositoryConfigs::default(),
        })
    }
}

/// The refusal of a `stages` table in `agents.toml`: the stage checks are set only in the rules file.
fn stages_only_in_rules(repo: &str) -> ConfigError {
    ConfigError::Parse(<toml::de::Error as serde::de::Error>::custom(format!(
        "the checks of the stages are set only in rules/{repo}.toml"
    )))
}

/// Refuses a `stages` table in `[repos.<repo>]` of `agents.toml`: the stage checks are set only in the rules file.
pub(super) fn refuse_repo_stages(table: &toml::Table) -> Result<(), ConfigError> {
    let Some(repos) = table.get("repos").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    for (repo, value) in repos {
        let Some(repo_table) = value.as_table() else {
            continue;
        };
        if repo_table.contains_key("stages") {
            return Err(stages_only_in_rules(repo));
        }
    }
    Ok(())
}

/// Checks that every repository has the keys required after the rules overlay and builds its [`RepoConfig`].
fn check_repos(repos: BTreeMap<RepoName, RawRepoConfig>) -> Result<BTreeMap<RepoName, RepoConfig>, ConfigError> {
    repos
        .into_iter()
        .map(|(name, raw)| {
            let repo = RepoConfig::try_from(raw).map_err(|error| {
                ConfigError::Parse(<toml::de::Error as serde::de::Error>::custom(format!(
                    "missing field `{}` in a [repos.{name}] table",
                    error.key
                )))
            })?;
            Ok((name, repo))
        })
        .collect()
}

/// Checks the `context`, `output` and `capabilities` of every agent, investigator and supervisor, in that order,
/// name by name.
fn check_agent_keys(
    agents: &BTreeMap<AgentName, AgentConfig>,
    investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>,
    supervisors: &BTreeMap<SupervisorName, SupervisorConfig>,
) -> Result<(), ConfigError> {
    for (name, agent) in agents {
        check_context(ContextKey::Agent, name.as_str(), agent.context)?;
        check_output(ContextKey::Agent, name.as_str(), agent.context, agent.output)?;
        check_capabilities(ContextKey::Agent, name.as_str(), &agent.capabilities)?;
    }
    for (name, investigator) in investigators {
        check_context(ContextKey::Investigator, name.as_str(), investigator.context)?;
        check_output(
            ContextKey::Investigator,
            name.as_str(),
            investigator.context,
            investigator.output,
        )?;
        check_capabilities(ContextKey::Investigator, name.as_str(), &investigator.capabilities)?;
    }
    for (name, supervisor) in supervisors {
        let config = &supervisor.investigator;
        check_context(ContextKey::Supervisor, name.as_str(), config.context)?;
        check_output(ContextKey::Supervisor, name.as_str(), config.context, config.output)?;
        check_capabilities(ContextKey::Supervisor, name.as_str(), &config.capabilities)?;
    }
    Ok(())
}

/// Checks that `[snapshot] keep` keeps at least one snapshot: a briefing is built from the newest one.
fn check_snapshot(snapshot: &Snapshot) -> Result<(), ConfigError> {
    if snapshot.keep == 0 {
        return Err(ConfigError::SnapshotKeepZero);
    }
    Ok(())
}

/// Checks that a request gets at least one try and the bad-result threshold is a percentage from 1 through 100.
fn check_workers(workers: RawWorkerSettings) -> Result<WorkerSettings, ConfigError> {
    if workers.tries == 0 {
        return Err(ConfigError::WorkersTriesZero);
    }
    if !(1..=100).contains(&workers.poor_percent) {
        return Err(ConfigError::WorkersPoorPercent {
            value: workers.poor_percent,
        });
    }
    Ok(WorkerSettings {
        tries: workers.tries,
        seconds: workers.seconds,
        wait_seconds: workers.wait_seconds,
        steps_per_task: workers.steps_per_task,
        step_wait_minutes: workers.step_wait_minutes,
        gate_triage: workers.gate_triage,
        checklist_minutes: workers.checklist_minutes,
        judge_last: workers.judge_last,
        poor_percent: workers.poor_percent,
    })
}

/// Checks that `[plan] roles` names no role that keeps no plan and no role twice, in the order the file gives.
fn check_plan(plan: &Plan) -> Result<(), ConfigError> {
    let mut seen: HashSet<Role> = HashSet::new();
    for role in &plan.roles {
        match role {
            Role::Solo | Role::Member | Role::Coordinator => {}
            Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => {
                return Err(ConfigError::PlanRole { role: *role });
            }
        }
        if !seen.insert(*role) {
            return Err(ConfigError::PlanRoleTwice { role: *role });
        }
    }
    Ok(())
}

/// Checks that every name of the `list` of `names` is an agent and is named once.
fn check_list(list: Tier, names: &[AgentName], agents: &BTreeMap<AgentName, AgentConfig>) -> Result<(), ConfigError> {
    let mut seen = HashSet::new();
    for name in names {
        if !agents.contains_key(name) {
            return Err(ConfigError::UnknownName {
                list,
                name: name.clone(),
            });
        }
        if !seen.insert(name) {
            return Err(ConfigError::DuplicateName {
                list,
                name: name.clone(),
            });
        }
    }
    Ok(())
}

/// Checks both tier lists in order, then requires each agent to belong to exactly one tier and no investigator.
fn check_tiers(
    normal: &[AgentName],
    workers: &[AgentName],
    agents: &BTreeMap<AgentName, AgentConfig>,
    investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>,
) -> Result<(), ConfigError> {
    check_list(Tier::Normal, normal, agents)?;
    check_list(Tier::Worker, workers, agents)?;
    let normal: HashSet<&AgentName> = normal.iter().collect();
    let workers: HashSet<&AgentName> = workers.iter().collect();
    if let Some(name) = workers.iter().find(|name| normal.contains(**name)) {
        return Err(ConfigError::NameInTwoLists {
            name: name.to_string(),
            first: Tier::Normal,
            second: Tier::Worker,
        });
    }
    if let Some(name) = agents
        .keys()
        .find(|name| !normal.contains(name) && !workers.contains(name))
    {
        return Err(ConfigError::AgentInNoList { name: name.clone() });
    }
    let investigators: HashSet<&str> = investigators.keys().map(InvestigatorName::as_str).collect();
    if let Some(name) = agents.keys().find(|name| investigators.contains(name.as_str())) {
        let first = if normal.contains(name) {
            Tier::Normal
        } else {
            Tier::Worker
        };
        return Err(ConfigError::NameInTwoLists {
            name: name.to_string(),
            first,
            second: Tier::Investigator,
        });
    }
    Ok(())
}

/// The valid namespaces of a capability.
const VALID_CAPABILITY_NAMESPACES: [&str; 6] = ["os", "arch", "build", "test", "hw", "net"];

/// Checks that every capability follows `<namespace>:<value>` syntax with a valid namespace and a value matching `[a-z0-9._-]+`.
fn check_capabilities(key: ContextKey, name: &str, capabilities: &[String]) -> Result<(), ConfigError> {
    for cap in capabilities {
        let Some((ns, val)) = cap.split_once(':') else {
            return Err(ConfigError::InvalidCapability {
                key,
                name: name.to_owned(),
                capability: cap.clone(),
                reason: "it must have namespace:value form",
            });
        };
        if !VALID_CAPABILITY_NAMESPACES.contains(&ns) {
            return Err(ConfigError::InvalidCapability {
                key,
                name: name.to_owned(),
                capability: cap.clone(),
                reason: "unknown capability namespace: valid namespaces are os, arch, build, test, hw, net",
            });
        }
        if val.is_empty() {
            return Err(ConfigError::InvalidCapability {
                key,
                name: name.to_owned(),
                capability: cap.clone(),
                reason: "value cannot be empty",
            });
        }
        if !val
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        {
            return Err(ConfigError::InvalidCapability {
                key,
                name: name.to_owned(),
                capability: cap.clone(),
                reason: "value must match [a-z0-9._-]+",
            });
        }
    }
    Ok(())
}

impl Config {
    /// Parses and validates the text of an `agents.toml`.
    ///
    /// # Errors
    /// [`ConfigError::TooLarge`] for a text over [`MAX_CONFIG_BYTES`]; [`ConfigError::Parse`] for text that is not
    /// valid TOML or not the format of the file; [`ConfigError::UnknownName`], [`ConfigError::DuplicateName`],
    /// [`ConfigError::NameInTwoLists`] and [`ConfigError::AgentInNoList`] for lists that do not fit the agents;
    /// [`ConfigError::PlanRole`] and [`ConfigError::PlanRoleTwice`] for a `[plan] roles` list that names a role
    /// without a plan or a role twice; [`ConfigError::SupervisorNameIsAgent`],
    /// [`ConfigError::SupervisorNameIsInvestigator`], [`ConfigError::SupervisorsRequireToken`] and
    /// [`ConfigError::SupervisorsRequireFullSandbox`] for a `[supervisors]` table that breaks the supervisor rules;
    /// [`ConfigError::Account`] for accounts or an agent's `account` that are refused (see [`AccountError`]).
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        if text.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                len: text.len(),
                max: MAX_CONFIG_BYTES,
            });
        }
        let table: toml::Table = text.parse().map_err(ConfigError::Parse)?;
        refuse_repo_stages(&table)?;
        let mut config = toml::from_str::<RawConfig>(text)
            .map_err(ConfigError::Parse)?
            .validate()?;
        config.supervisor_order = supervisor_order::from_source(text)?;
        Ok(config)
    }

    /// Parses `agents.toml` and lays the rules file of each repository over it.
    ///
    /// # Errors
    /// Any error of [`Config::from_toml_str`] or a rules-file refusal: [`ConfigError::RulesMachineWide`],
    /// [`ConfigError::RulesTwice`], [`ConfigError::RulesUnknownRepo`], [`ConfigError::RulesParse`] or
    /// [`ConfigError::RulesInvalid`].
    pub fn for_repos(text: &str, rules: &BTreeMap<RepoName, String>) -> Result<RepoConfigs, ConfigError> {
        rules::for_repos(text, rules)
    }

    /// The effective configuration of `repo` attached to this global configuration by the runtime settings, if the
    /// repository has a rules file.
    #[must_use]
    pub fn repository_config(&self, repo: &RepoName) -> Option<&Config> {
        self.repository_configs.0.get(repo)
    }

    /// Whether any rules file in the installation declares a `[resources.NAME]`.
    #[must_use]
    pub const fn has_resources(&self) -> bool {
        self.repository_configs.1
    }

    /// Checks that every stage token named by a rules file's checks is set in `[stage_tokens]` of `secrets`.
    ///
    /// # Errors
    /// [`ConfigError::StageTokenMissing`] naming the rules file's repository, the stage, the check and the token
    /// absent from `secrets.toml`.
    pub fn check_stage_tokens(&self, secrets: &Secrets) -> Result<(), ConfigError> {
        for (repo, config) in &self.repository_configs.0 {
            let Some(configured) = config.repo(repo) else {
                continue;
            };
            for (stage, checks) in configured.stages().iter() {
                for check in checks {
                    let Some(token) = check.token() else {
                        continue;
                    };
                    if !secrets.stage_tokens().contains_key(token) {
                        return Err(ConfigError::StageTokenMissing(Box::new(MissingStageToken {
                            repo: repo.clone(),
                            stage: stage.as_str(),
                            check: check.name().clone(),
                            token: token.clone(),
                        })));
                    }
                }
            }
        }
        Ok(())
    }

    /// Attaches `effective` and `has_resources` to this global configuration.
    pub(super) fn attach_repository_configs(&mut self, effective: BTreeMap<RepoName, Config>, has_resources: bool) {
        self.repository_configs = RepositoryConfigs(effective, has_resources);
    }

    /// The language of the texts only the human reads.
    #[must_use]
    pub fn language(&self) -> &Language {
        &self.language
    }

    /// Every normal agent and worker, by name.
    #[must_use]
    pub fn agents(&self) -> &BTreeMap<AgentName, AgentConfig> {
        &self.agents
    }

    /// The agent named `name`, if there is one.
    #[must_use]
    pub fn agent(&self, name: &AgentName) -> Option<&AgentConfig> {
        self.agents.get(name)
    }

    /// The normal agents, in the order of the list.
    #[must_use]
    pub fn normal_agents(&self) -> &[AgentName] {
        &self.normal
    }

    /// The workers in the order of delegation: a request goes to the first free one.
    #[must_use]
    pub fn worker_agents(&self) -> &[AgentName] {
        &self.workers
    }

    /// The investigators, by name.
    #[must_use]
    pub fn investigators(&self) -> &BTreeMap<InvestigatorName, InvestigatorConfig> {
        &self.investigators
    }

    /// The investigators that serve general work — reviews, investigations, teams and hand-overs —, by name: every
    /// investigator but a `security_only` one, which only a security check may choose.
    pub fn general_investigators(&self) -> impl Iterator<Item = &InvestigatorName> {
        self.investigators
            .iter()
            .filter(|(_, investigator)| !investigator.security_only)
            .map(|(name, _)| name)
    }

    /// Supervisor names in their order of declaration in the configuration source.
    #[must_use]
    pub fn supervisor_order(&self) -> &[SupervisorName] {
        &self.supervisor_order
    }

    /// The supervisors of `[supervisors.NAME]`, by name; empty in a file without the table.
    #[must_use]
    pub fn supervisors(&self) -> &BTreeMap<SupervisorName, SupervisorConfig> {
        &self.supervisors
    }

    /// The accounts of `[accounts.NAME]`, by name; empty in a file that defines none.
    #[must_use]
    pub fn accounts(&self) -> &BTreeMap<AccountName, Account> {
        &self.accounts
    }

    /// Checks the `[account_env.NAME]` tables of `secrets` against the accounts of this configuration.
    ///
    /// # Errors
    /// [`AccountSecretsError::NoAccount`] for a table of an account that `agents.toml` does not define;
    /// [`AccountSecretsError::VariableTwice`] for a variable that is in an account's `env` and in its table of
    /// `secrets.toml`. The errors name the account and the variable, never a value.
    pub fn check_account_env(&self, secrets: &Secrets) -> Result<(), AccountSecretsError> {
        accounts::check_secrets(self, secrets)
    }

    /// The investigator named `name`, if there is one.
    #[must_use]
    pub fn investigator(&self, name: &InvestigatorName) -> Option<&InvestigatorConfig> {
        self.investigators.get(name)
    }

    /// The account the agent or investigator named `name` runs with; `None` for one without an account and for a name the
    /// configuration does not have. An agent and an investigator never share a name, so the name tells which it is.
    #[must_use]
    pub fn account_of(&self, name: &AgentName) -> Option<&AccountName> {
        if let Some(agent) = self.agent(name) {
            return agent.account.as_ref();
        }
        self.investigators()
            .iter()
            .find(|(investigator, _)| AgentName::from(*investigator) == *name)
            .and_then(|(_, investigator)| investigator.account.as_ref())
    }

    /// The `[sandbox]` settings: default mode and extra allowed paths.
    #[must_use]
    pub const fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    /// Isolation and cache policy for verification of committed code.
    #[must_use]
    pub const fn verify(&self) -> &Verify {
        &self.verify
    }

    /// The `[control]` section: whether the owner's token is required of the command line and the dashboard.
    #[must_use]
    pub const fn control(&self) -> Control {
        self.control
    }

    /// The effective sandbox mode for `name` (an agent in `[agents]` or an investigator in `[investigators]`):
    /// the agent's own `sandbox` when set, otherwise the global `[sandbox] mode`.
    /// For a name not in `[agents]` or `[investigators]`, returns the global `[sandbox] mode`.
    #[must_use]
    pub fn sandbox_mode_of(&self, name: &AgentName) -> SandboxMode {
        if let Some(agent) = self.agent(name) {
            return agent.sandbox.unwrap_or(self.sandbox.mode());
        }
        self.investigators()
            .iter()
            .find(|(investigator, _)| AgentName::from(*investigator) == *name)
            .and_then(|(_, investigator)| investigator.sandbox)
            .unwrap_or(self.sandbox.mode())
    }

    /// Checks that every extra path in `[sandbox]` resolves against `home` and exists according to `exists`.
    ///
    /// # Errors
    /// [`SandboxPathError`] naming the first path that fails to resolve or does not exist.
    pub fn check_sandbox_paths(
        &self,
        home: &AbsolutePath,
        exists: impl FnMut(&std::path::Path) -> bool,
    ) -> Result<(), SandboxPathError> {
        self.sandbox.check_extra_paths(home, exists)
    }

    /// The programs and the agents' `PATH`.
    #[must_use]
    pub fn binaries(&self) -> &Binaries {
        &self.binaries
    }

    /// Cargo cache policy for agent CLIs and repository gates.
    #[must_use]
    pub const fn build(&self) -> &Build {
        &self.build
    }

    /// The hang watchdog.
    #[must_use]
    pub fn watchdog(&self) -> &Watchdog {
        &self.watchdog
    }

    /// The deadline for an investigator to answer a request.
    #[must_use]
    pub fn investigations(&self) -> &Investigations {
        &self.investigations
    }

    /// The provider limit pauses.
    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Free space thresholds for releasing build directories and preventing new runs.
    #[must_use]
    pub fn disk(&self) -> &Disk {
        &self.disk
    }

    /// The snapshots of worktrees: the size above which one is logged with a warning.
    #[must_use]
    pub const fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// What a restart of the daemon does with the runs it cut: the session they go on in.
    #[must_use]
    pub const fn restart(&self) -> &Restart {
        &self.restart
    }

    /// The bound on a session's context for an agent that has none of its own: `[session]`.
    #[must_use]
    pub const fn session(&self) -> &Session {
        &self.session
    }

    /// The publication tries and notifications.
    #[must_use]
    pub const fn publish(&self) -> &Publish {
        &self.publish
    }

    /// The merges refused for a conflict: how many lead passes a round may spend on them.
    #[must_use]
    pub const fn merge(&self) -> &Merge {
        &self.merge
    }

    /// The review fix passes.
    #[must_use]
    pub fn review(&self) -> &Review {
        &self.review
    }

    /// Optional security review policy.
    #[must_use]
    pub const fn security(&self) -> &Security {
        &self.security
    }

    /// The identity of the agents' commits.
    #[must_use]
    pub fn git(&self) -> &GitIdentity {
        &self.git
    }

    /// The trusted GitHub accounts.
    #[must_use]
    pub fn github(&self) -> &Github {
        &self.github
    }

    /// The notification command and directory.
    #[must_use]
    pub fn notifications(&self) -> &Notifications {
        &self.notifications
    }

    /// How the questions reach the human: how a file is opened and the editor of `agent answer`.
    #[must_use]
    pub fn questions(&self) -> &Questions {
        &self.questions
    }

    /// Whether the history is written and how long a text it keeps.
    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Which of the daemon's own log events are kept.
    #[must_use]
    pub const fn log(&self) -> &Log {
        &self.log
    }

    /// Serena soft enforcement settings.
    #[must_use]
    pub const fn serena(&self) -> &SerenaSettings {
        &self.serena
    }

    /// Limits for findings included in a run message: `[findings]`.
    #[must_use]
    pub const fn findings(&self) -> &Findings {
        &self.findings
    }

    /// Limits of the supervisors' room: `[supervision]`.
    #[must_use]
    pub const fn supervision(&self) -> &SupervisionSettings {
        &self.supervision
    }

    /// When a run that holds uncommitted work is reminded to commit it: `[commit_reminder]`.
    #[must_use]
    pub const fn commit_reminder(&self) -> &CommitReminder {
        &self.commit_reminder
    }

    /// What the harness does with the result of a worker.
    #[must_use]
    pub const fn workers(&self) -> &WorkerSettings {
        &self.worker_settings
    }

    /// Which roles keep a plan of their task, and how often a run goes back for it.
    #[must_use]
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// Whether a task whose runs go bad is started in a new session, and how often.
    #[must_use]
    pub fn replacement(&self) -> Replacement {
        self.replacement.clone()
    }

    /// Policy the daemon applies to a coordinator's split proposal: its size limit and how many corrections it gets.
    #[must_use]
    pub fn split(&self) -> Split {
        self.split.policy()
    }

    /// Unit used when applying the split estimate limit.
    #[must_use]
    pub fn split_unit(&self) -> &str {
        self.split.unit()
    }

    /// The dashboard's address and logins.
    #[must_use]
    pub fn web(&self) -> &Web {
        &self.web
    }

    /// The repository named `name`, if the configuration has it.
    #[must_use]
    pub fn repo(&self, name: &RepoName) -> Option<&RepoConfig> {
        self.repos.get(name)
    }

    /// Names of all repositories configured under `[repos.*]`.
    pub fn repo_names(&self) -> impl Iterator<Item = &RepoName> {
        self.repos.keys()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A configuration that sets every setting to something other than its default.
    const FULL: &str = r#"
language = "Polish"

[agents.claude-1]
cli = "claude"
model = "sonnet"

[agents.codex-1]
cli = "codex"
args = ["-c", "model_reasoning_effort=\"medium\""]

[agents.glm]
cli = "opencode"
model = "deepinfra/zai-org/GLM-5.3-Flash"

[agents.qwen]
cli = "opencode"
model = "openrouter/@preset/qwen-worker"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[investigators.inv-codex]
cli = "codex"
args = ["-c", "model_reasoning_effort=\"high\""]

[tiers]
normal = ["codex-1", "claude-1"]
workers = ["qwen", "glm"]

[binaries]
claude = "/opt/claude/bin/claude"
codex = "codex"
agy = "/opt/agy"
opencode = "/opt/opencode"
agentbus = "/usr/local/bin/agentbus"
serena = "serena"
agent_path = ["/opt/bin", "/usr/bin"]

[watchdog]
hang_minutes = 45
hang_strikes = 2
asleep_minutes = 9

[limits]
quota_pause_minutes = 60
rate_limit_pause_minutes = 2
tail_lines = 50

[review]
fix_passes = 0

[git]
name = "{agent} żółć"
email = "{agent}@example.com"
signing_key = "/home/dev/.ssh/signing"

[github]
trusted_accounts = ["Octo-Cat", "ms-ai-agents"]

[notifications]
command = ["/usr/local/bin/notify", "--topic", "agents"]
directory = "/var/notify"

[web]
listen = "[::1]:9000"
allowed_logins = ["you@example.com", "Other@Example.com"]

[repos.team-agents]
base_branch = "main"
gate = ["make", "gate"]
gate_timeout_minutes = 45

[repos.other]
base_branch = "develop"
gate = ["/usr/bin/cargo", "test"]
"#;

    /// Two agents, one of each tier, and an investigator, for the cases that break one rule.
    const BASE: &str = r#"
[agents.claude-1]
cli = "claude"

[agents.qwen]
cli = "opencode"

[investigators.inv-opus]
cli = "claude"
"#;

    fn config(text: &str) -> Config {
        Config::from_toml_str(text).unwrap()
    }

    fn failure(text: &str) -> ConfigError {
        Config::from_toml_str(text).unwrap_err()
    }

    fn agent(name: &str) -> AgentName {
        name.parse().unwrap()
    }

    fn investigator(name: &str) -> InvestigatorName {
        name.parse().unwrap()
    }

    fn minutes(n: u64) -> Duration {
        Duration::from_secs(n * 60)
    }

    /// The line, counted from 1, of the byte `err` points at in `text`, if it is a parse error that points at one.
    fn error_line(text: &str, err: &ConfigError) -> Option<usize> {
        let ConfigError::Parse(source) = err else {
            panic!("not a parse error: {err:?}");
        };
        source
            .span()
            .map(|span| text.get(..span.start).unwrap().matches('\n').count() + 1)
    }

    /// The line, counted from 1, of the first line of `text` that is `marker`.
    fn line_of(text: &str, marker: &str) -> usize {
        text.lines().position(|line| line == marker).unwrap() + 1
    }

    #[test]
    fn loop_failures_defaults_to_30() {
        assert_eq!(config("").watchdog().loop_failures, 30);
    }

    #[test]
    fn loop_failures_is_read_from_the_file() {
        assert_eq!(config("[watchdog]\nloop_failures = 7\n").watchdog().loop_failures, 7);
        assert_eq!(config("[watchdog]\nloop_failures = 0\n").watchdog().loop_failures, 0);
    }

    #[test]
    fn the_nothing_wake_delay_is_read_from_the_watchdog_section_and_is_five_minutes_by_default() {
        let given = config("[watchdog]\nnothing_wake_minutes = 9\n");
        assert_eq!(given.watchdog().nothing_wake_minutes.as_duration(), minutes(9));
        let default = config("");
        assert_eq!(default.watchdog().nothing_wake_minutes.as_duration(), minutes(5));
    }

    #[test]
    fn an_empty_file_is_the_default_configuration() {
        for text in ["", "\n", "# only a comment\n"] {
            let config = config(text);
            assert!(config.language().is_english());
            assert_eq!(config.agents().len(), 0);
            assert_eq!(config.normal_agents(), Vec::<AgentName>::new());
            assert_eq!(config.worker_agents(), Vec::<AgentName>::new());
            assert_eq!(config.investigators().len(), 0);
            assert_eq!(config.binaries(), &Binaries::default());
            assert_eq!(config.watchdog().hang_minutes.as_duration(), minutes(30));
            assert_eq!(config.watchdog().hang_strikes.get(), 3);
            assert_eq!(config.watchdog().asleep_minutes.as_duration(), minutes(5));
            assert_eq!(config.limits().quota_pause_minutes.as_duration(), minutes(30));
            assert_eq!(config.limits().rate_limit_pause_minutes.as_duration(), minutes(5));
            assert_eq!(config.limits().tail_lines.get(), 30);
            assert_eq!(config.review().fix_passes, 5);
            assert_eq!(config.git(), &GitIdentity::default());
            assert_eq!(config.github().trusted_accounts, Vec::<GithubLogin>::new());
            assert_eq!(config.notifications(), &Notifications::default());
            assert_eq!(config.web().listen.to_string(), "127.0.0.1:8787");
            assert_eq!(config.web().allowed_logins, Vec::<TailscaleLogin>::new());
        }
    }

    #[test]
    fn the_defaults_are_what_the_documentation_says() {
        let binaries = Binaries::default();
        assert_eq!(binaries.claude.as_path().to_str(), Some("claude"));
        assert_eq!(binaries.agy.as_path().to_str(), Some("agy"));
        assert_eq!(binaries.serena, None);
        let path: Vec<_> = binaries
            .agent_path
            .iter()
            .map(|dir| dir.as_path().to_str().unwrap())
            .collect();
        assert_eq!(path, ["/usr/local/bin", "/usr/bin", "/bin"]);
        let git = GitIdentity::default();
        assert_eq!(git.name.render(&agent("claude-1")), "claude-1 (team-agents)");
        assert_eq!(git.email.render(&agent("claude-1")), "claude-1@team-agents.invalid");
        assert_eq!(git.signing_key, None);
    }

    #[test]
    fn a_full_file_is_read_into_its_parts() {
        let config = config(FULL);

        assert_eq!(config.language().as_str(), "Polish");
        assert_eq!(config.agents().len(), 4);
        let codex = config.agent(&agent("codex-1")).unwrap();
        assert_eq!(codex.cli, CliKind::Codex);
        assert_eq!(codex.model, None);
        assert_eq!(codex.args.as_slice(), ["-c", "model_reasoning_effort=\"medium\""]);
        let claude = config.agent(&agent("claude-1")).unwrap();
        assert_eq!(claude.model.as_ref().map(ModelName::as_str), Some("sonnet"));
        assert_eq!(claude.args, CliArgs::default());
        assert_eq!(config.agent(&agent("nobody")), None);

        let opus = config.investigator(&investigator("inv-opus")).unwrap();
        assert_eq!(
            (opus.cli, opus.model.as_ref().map(ModelName::as_str)),
            (CliKind::Claude, Some("opus"))
        );
        assert_eq!(config.investigator(&investigator("nobody")), None);

        assert_eq!(
            config.binaries().agentbus.as_path().to_str(),
            Some("/usr/local/bin/agentbus")
        );
        assert_eq!(
            config.binaries().serena.as_ref().map(|p| p.as_path().to_str()),
            Some(Some("serena"))
        );
        assert_eq!(config.binaries().agent_path.len(), 2);
        assert_eq!(config.watchdog().hang_minutes.as_duration(), minutes(45));
        assert_eq!(config.watchdog().hang_strikes.get(), 2);
        assert_eq!(config.watchdog().asleep_minutes.as_duration(), minutes(9));
        assert_eq!(config.limits().quota_pause_minutes.as_duration(), minutes(60));
        assert_eq!(config.limits().rate_limit_pause_minutes.as_duration(), minutes(2));
        assert_eq!(config.limits().tail_lines.get(), 50);
        assert_eq!(config.review().fix_passes, 0);
        assert_eq!(config.git().name.render(&agent("qwen")), "qwen żółć");
        assert_eq!(config.git().email.render(&agent("qwen")), "qwen@example.com");
        assert_eq!(
            config.git().signing_key.as_ref().unwrap().as_path().to_str(),
            Some("/home/dev/.ssh/signing")
        );
        let trusted: Vec<_> = config
            .github()
            .trusted_accounts
            .iter()
            .map(GithubLogin::as_str)
            .collect();
        assert_eq!(trusted, ["octo-cat", "ms-ai-agents"]);
        let notify = config.notifications().command.as_ref().unwrap();
        assert_eq!(notify.program().as_path().to_str(), Some("/usr/local/bin/notify"));
        assert_eq!(notify.args().as_slice(), ["--topic", "agents"]);
        assert_eq!(
            config.notifications().directory.as_ref().unwrap().as_path().to_str(),
            Some("/var/notify")
        );
        assert_eq!(config.web().listen.to_string(), "[::1]:9000");
        let logins: Vec<_> = config.web().allowed_logins.iter().map(TailscaleLogin::as_str).collect();
        assert_eq!(logins, ["you@example.com", "other@example.com"]);
    }

    #[test]
    fn the_order_of_the_lists_is_kept() {
        let config = config(FULL);
        assert_eq!(config.normal_agents(), [agent("codex-1"), agent("claude-1")]);
        // The order of delegation: the first free worker of this list gets the request.
        assert_eq!(config.worker_agents(), [agent("qwen"), agent("glm")]);
    }

    #[test]
    fn a_file_without_plan_keeps_a_plan_for_solo_members_and_coordinators_three_times() {
        let plan = config("").plan().clone();

        assert_eq!(plan.roles, [Role::Solo, Role::Member, Role::Coordinator]);
        assert_eq!(plan.bounces, 3);
    }

    #[test]
    fn the_plan_table_says_which_roles_keep_a_plan_and_how_often_a_run_goes_back() {
        let plan = config("[plan]\nroles = [\"member\"]\nbounces = 0\n").plan().clone();

        assert_eq!(plan.roles, [Role::Member]);
        assert_eq!(plan.bounces, 0);
    }

    #[test]
    fn plan_check_defaults_and_configured_values() {
        let default_plan = config("").plan().clone();
        assert_eq!(default_plan.check_seconds(), 120);
        assert_eq!(default_plan.check_refuse(), ["agent gate", "make gate"]);

        let configured = config("[plan]\ncheck_seconds = 30\ncheck_refuse = [\"cargo test\"]\n")
            .plan()
            .clone();
        assert_eq!(configured.check_seconds(), 30);
        assert_eq!(configured.check_refuse(), ["cargo test"]);
    }

    #[test]
    fn a_file_without_workers_gets_two_tries_and_no_time_limit() {
        let workers = config("").workers().clone();

        assert_eq!(workers.tries(), 2);
        assert_eq!(workers.seconds(), 0);
    }

    #[test]
    fn the_workers_table_says_how_many_tries_and_how_long_a_run() {
        let workers = config("[workers]\ntries = 3\nseconds = 900\n").workers().clone();

        assert_eq!(workers.tries(), 3);
        assert_eq!(workers.seconds(), 900);
    }

    #[test]
    fn workers_tries_may_be_one_and_refuse_zero_or_a_fraction() {
        assert_eq!(config("[workers]\ntries = 1\n").workers().tries(), 1);
        assert!(matches!(
            failure("[workers]\ntries = 0\n"),
            ConfigError::WorkersTriesZero
        ));
        for text in ["[workers]\ntries = 1.5\n", "[workers]\nseconds = -1\n"] {
            let error = failure(text);

            assert!(matches!(&error, ConfigError::Parse(_)), "{text}: {error:?}");
        }
    }

    #[test]
    fn the_template_has_the_workers_table_and_loads_to_its_defaults() {
        let template = include_str!("../../../config/agents.example.toml");
        let workers = Config::from_toml_str(template)
            .expect("the example loads")
            .workers()
            .clone();

        assert!(template.contains("[workers]"));
        assert_eq!(workers.tries(), 2);
        assert_eq!(workers.seconds(), 0);
    }

    #[test]
    fn a_plan_role_whose_task_never_keeps_a_plan_is_refused() {
        for role in [Role::Worker, Role::Reviewer] {
            let error = failure(&format!("[plan]\nroles = [\"{role}\"]\n"));

            assert!(
                matches!(&error, ConfigError::PlanRole { role: refused } if *refused == role),
                "{role}: {error:?}"
            );
        }
    }

    #[test]
    fn a_plan_role_named_twice_is_refused() {
        let error = failure("[plan]\nroles = [\"solo\", \"member\", \"solo\"]\n");

        assert!(
            matches!(&error, ConfigError::PlanRoleTwice { role: Role::Solo }),
            "{error:?}"
        );
    }

    #[test]
    fn investigators_are_listed_by_name() {
        let names: Vec<_> = config(FULL)
            .investigators()
            .keys()
            .map(InvestigatorName::as_str)
            .collect::<Vec<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(names, ["inv-codex", "inv-opus"]);
    }

    #[test]
    fn each_cli_runs_its_own_program() {
        let config = config(FULL);
        let programs: Vec<_> = CliKind::ALL
            .iter()
            .map(|&kind| config.binaries().program(kind).as_path().to_str().unwrap())
            .collect();
        assert_eq!(
            programs,
            ["/opt/claude/bin/claude", "codex", "/opt/agy", "/opt/opencode"]
        );
    }

    #[test]
    fn a_repository_has_a_base_branch_a_gate_and_a_timeout() {
        let config = config(FULL);
        let repo = config.repo(&"team-agents".parse().unwrap()).unwrap();
        assert_eq!(repo.base_branch.as_str(), "main");
        assert_eq!(repo.gate.program().as_path().to_str(), Some("make"));
        assert_eq!(repo.gate.args().as_slice(), ["gate"]);
        assert_eq!(repo.gate_timeout_minutes.as_duration(), minutes(45));

        let other = config.repo(&"other".parse().unwrap()).unwrap();
        assert_eq!(other.base_branch.as_str(), "develop");
        assert_eq!(other.gate_timeout_minutes.as_duration(), minutes(30));

        assert_eq!(config.repo(&"unknown".parse().unwrap()), None);
    }

    #[test]
    fn a_list_naming_a_missing_agent_is_refused_with_the_list_and_the_name() {
        let cases = [
            (r#"normal = ["claude-1", "ghost"]"#, Tier::Normal, "ghost"),
            (
                r#"normal = ["claude-1"]
workers = ["ghost"]"#,
                Tier::Worker,
                "ghost",
            ),
            // An investigator is not an agent, so a list may not name one.
            (
                r#"normal = ["claude-1", "inv-opus"]
workers = ["qwen"]"#,
                Tier::Normal,
                "inv-opus",
            ),
        ];
        for (tiers, list, name) in cases {
            let text = format!("{BASE}\n[tiers]\n{tiers}\n");
            let err = failure(&text);
            assert!(
                matches!(&err, ConfigError::UnknownName { list: l, name: n } if *l == list && n.as_str() == name),
                "{tiers}: {err:?}"
            );
        }
    }

    #[test]
    fn a_list_naming_an_agent_twice_is_refused_with_the_list_and_the_name() {
        let cases = [
            (
                r#"normal = ["claude-1", "claude-1"]
workers = ["qwen"]"#,
                Tier::Normal,
                "claude-1",
            ),
            (
                r#"normal = ["claude-1"]
workers = ["qwen", "qwen"]"#,
                Tier::Worker,
                "qwen",
            ),
        ];
        for (tiers, list, name) in cases {
            let text = format!("{BASE}\n[tiers]\n{tiers}\n");
            let err = failure(&text);
            assert!(
                matches!(&err, ConfigError::DuplicateName { list: l, name: n } if *l == list && n.as_str() == name),
                "{tiers}: {err:?}"
            );
        }
    }

    #[test]
    fn a_name_in_both_lists_is_refused_with_that_name() {
        let text = format!("{BASE}\n[tiers]\nnormal = [\"claude-1\", \"qwen\"]\nworkers = [\"qwen\"]\n");
        let err = failure(&text);
        assert!(
            matches!(&err, ConfigError::NameInTwoLists { name, first: Tier::Normal, second: Tier::Worker } if name == "qwen"),
            "{err:?}"
        );
    }

    #[test]
    fn a_name_that_is_an_agent_and_an_investigator_is_refused_with_the_agents_list() {
        for (tiers, first) in [
            (
                "normal = [\"claude-1\", \"inv-opus\"]\nworkers = [\"qwen\"]",
                Tier::Normal,
            ),
            (
                "normal = [\"claude-1\"]\nworkers = [\"qwen\", \"inv-opus\"]",
                Tier::Worker,
            ),
        ] {
            let text = format!("{BASE}\n[agents.inv-opus]\ncli = \"claude\"\n\n[tiers]\n{tiers}\n");
            let err = failure(&text);
            assert!(
                matches!(&err, ConfigError::NameInTwoLists { name, first: f, second: Tier::Investigator } if name == "inv-opus" && *f == first),
                "{tiers}: {err:?}"
            );
        }
    }

    #[test]
    fn an_agent_in_no_list_is_refused_with_its_name() {
        let text = format!("{BASE}\n[tiers]\nnormal = [\"claude-1\"]\n");
        let err = failure(&text);
        assert!(
            matches!(&err, ConfigError::AgentInNoList { name } if name.as_str() == "qwen"),
            "{err:?}"
        );

        // No `[tiers]` at all: the agents are in no list either.
        let err = failure(BASE);
        assert!(matches!(&err, ConfigError::AgentInNoList { .. }), "{err:?}");
    }

    #[test]
    fn unknown_keys_are_refused_with_the_line_of_the_key() {
        let cases = [
            "lang = \"English\"",
            "[agents.a]\ncli = \"claude\"\nmodle = \"x\"",
            "[investigators.a]\ncli = \"claude\"\nmodle = \"x\"",
            "[tiers]\nnormal = []\nspare = []",
            "[binaries]\nclaud = \"claude\"",
            "[watchdog]\nhang_minute = 3",
            "[limits]\ntail = 3",
            "[review]\npasses = 3",
            "[git]\nemail_address = \"a@b\"",
            "[github]\ntrusted = []",
            "[notifications]\ncmd = [\"x\"]",
            "[web]\nlogins = []",
            "[repos.x]\nbase_branch = \"main\"\ngate = [\"make\"]\ntimeout = 3",
        ];
        for text in cases {
            let err = failure(text);
            let marker = text.lines().last().unwrap();
            assert_eq!(error_line(text, &err), Some(line_of(text, marker)), "{text:?}");
        }
    }

    #[test]
    fn an_unknown_section_is_refused_with_the_line_of_its_header() {
        let text = "language = \"English\"\n\n[unknown_section]\nx = 1\n";
        let err = failure(text);
        assert_eq!(error_line(text, &err), Some(3));
    }

    #[test]
    fn a_value_its_type_refuses_is_refused_with_the_line_of_the_value() {
        let cases = [
            "[agents.Bad_Name]\ncli = \"claude\"",
            "[agents.a]\ncli = \"gpt\"",
            "[agents.a]\ncli = \"claude\"\nmodel = \"two words\"",
            "[agents.a]\ncli = \"claude\"\nargs = \"-c x\"",
            "[agents.a]\ncli = \"claude\"\nargs = [1]",
            "[investigators.a]\ncli = \"\"",
            "[tiers]\nnormal = [\"Not Valid\"]",
            "[binaries]\nclaude = \"./claude\"",
            "[binaries]\nagent_path = [\"bin\"]",
            "[watchdog]\nhang_minutes = 0",
            "[watchdog]\nhang_strikes = 0",
            "[watchdog]\nhang_minutes = \"30\"",
            "[limits]\ntail_lines = -1",
            "[review]\nfix_passes = -1",
            "[review]\nfix_passes = \"5\"",
            "[git]\nname = \"{who}\"",
            "[git]\nsigning_key = \"id_ed25519\"",
            "[github]\ntrusted_accounts = [\"-x\"]",
            "[notifications]\ncommand = []",
            "[notifications]\ndirectory = \"notifications\"",
            "[web]\nlisten = \"0.0.0.0:8787\"",
            "[web]\nallowed_logins = [\"nobody\"]",
            "language = \"Brazilian Portuguese\"",
            "language = 5",
            "[repos.\"a/b\"]\nbase_branch = \"main\"\ngate = [\"make\"]",
            "[repos.x]\ngate = [\"make\"]\nbase_branch = \"bad branch\"",
            "[repos.x]\nbase_branch = \"main\"\ngate = [\"./make\"]",
            "[repos.x]\nbase_branch = \"main\"\ngate = [\"make\"]\ngate_timeout_minutes = 0",
        ];
        for text in cases {
            let err = failure(text);
            let marker = text.lines().last().unwrap();
            let line = if text.contains("[agents.Bad_Name]") || text.contains("[repos.\"a/b\"]") {
                1
            } else {
                line_of(text, marker)
            };
            assert_eq!(error_line(text, &err), Some(line), "{text:?}");
        }
    }

    #[test]
    fn a_repository_without_its_gate_or_base_branch_is_refused() {
        for text in [
            "[repos.x]\nbase_branch = \"main\"",
            "[repos.x]\ngate = [\"make\"]",
            "[agents.a]\ncliii = \"claude\"",
            "[agents.a]\nmodel = \"x\"",
        ] {
            let err = failure(text);
            assert!(matches!(err, ConfigError::Parse(_)), "{text:?}");
        }
    }

    #[test]
    fn text_that_is_not_toml_is_a_parse_error_with_its_line() {
        for (text, line) in [
            ("language = \n", 1),
            ("language = \"English\"\n[agents\n", 2),
            ("language = \"English\"\nlanguage = \"Polish\"\n", 2),
            ("[agents.a]\ncli = \"claude\"\n[agents.a]\ncli = \"claude\"\n", 3),
            ("\u{0}", 1),
        ] {
            let err = failure(text);
            assert_eq!(error_line(text, &err), Some(line), "{text:?}");
        }
    }

    #[test]
    fn a_text_over_the_limit_is_refused_and_one_at_the_limit_is_read() {
        let at_the_limit = "#".repeat(MAX_CONFIG_BYTES);
        assert_eq!(Config::from_toml_str(&at_the_limit).unwrap().agents().len(), 0);

        let over = format!("{at_the_limit}#");
        let err = failure(&over);
        assert!(
            matches!(err, ConfigError::TooLarge { len, max } if len == MAX_CONFIG_BYTES + 1 && max == MAX_CONFIG_BYTES),
            "{err:?}"
        );
    }

    #[test]
    fn non_ascii_text_in_values_and_comments_is_read() {
        let config = config("# zażółć gęślą jaźń\n[git]\nname = \"{agent} ✓\"\n");
        assert_eq!(config.git().name.render(&agent("a")), "a ✓");
    }

    #[test]
    fn configuration_without_disk_reads_default_thresholds() {
        let text = "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.disk().low_free_gb, 100);
        assert_eq!(config.disk().min_free_gb, 20);
    }

    #[test]
    fn configuration_without_snapshot_reads_the_default_warning_size() {
        let config =
            Config::from_toml_str("[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n").unwrap();
        assert_eq!(config.snapshot().warn_mb, 200);
    }

    #[test]
    fn configuration_without_merge_reads_three_conflict_passes() {
        let config =
            Config::from_toml_str("[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n").unwrap();
        assert_eq!(config.merge().conflict_passes, 3);
    }

    #[test]
    fn configuration_with_merge_reads_the_conflict_passes() {
        let text =
            "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n\n[merge]\nconflict_passes = 2\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.merge().conflict_passes, 2);
    }

    #[test]
    fn configuration_with_snapshot_reads_the_warning_size() {
        let text =
            "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n\n[snapshot]\nwarn_mb = 50\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.snapshot().warn_mb, 50);
    }

    #[test]
    fn configuration_with_disk_reads_custom_thresholds() {
        let text = "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n\n[disk]\nlow_free_gb = 50\nmin_free_gb = 10\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.disk().low_free_gb, 50);
        assert_eq!(config.disk().min_free_gb, 10);
    }

    #[test]
    fn disk_reclaim_is_on_by_default() {
        let config = config("[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n");
        assert!(config.disk().reclaim);
    }

    #[test]
    fn disk_reclaim_is_on_with_a_legacy_disk_table() {
        let text = "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n\n[disk]\nlow_free_gb = 50\nmin_free_gb = 10\n";
        let config = config(text);
        assert!(config.disk().reclaim);
        assert_eq!(config.disk().low_free_gb, 50);
        assert_eq!(config.disk().min_free_gb, 10);
    }

    #[test]
    fn disk_reclaim_can_be_switched_off() {
        let text =
            "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n\n[disk]\nreclaim = false\n";
        let config = config(text);
        assert!(!config.disk().reclaim);
    }

    #[test]
    fn disk_reclaim_must_be_a_boolean() {
        let error = failure("[disk]\nreclaim = \"yes\"\n");
        assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
    }

    #[test]
    fn configuration_without_publish_reads_three_tries() {
        let config =
            Config::from_toml_str("[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n").unwrap();
        assert_eq!(config.publish().tries, 3);
    }

    #[test]
    fn configuration_with_publish_reads_the_tries() {
        let text = "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n\n[publish]\ntries = 5\n";
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.publish().tries, 5);
    }

    #[test]
    fn share_answer_minutes_defaults_to_sixty() {
        assert_eq!(config("").limits().share_answer_minutes, 60);
        assert_eq!(config("[limits]\ntail_lines = 5\n").limits().share_answer_minutes, 60);
    }

    #[test]
    fn share_answer_minutes_zero_means_no_deadline() {
        assert_eq!(
            config("[limits]\nshare_answer_minutes = 0\n")
                .limits()
                .share_answer_minutes,
            0
        );
        assert_eq!(
            config("[limits]\nshare_answer_minutes = 15\n")
                .limits()
                .share_answer_minutes,
            15
        );
    }

    #[test]
    fn a_task_is_woken_twice_for_one_unread_message_unless_the_file_says_otherwise() {
        assert_eq!(config("").limits().wake_ups_per_message, 2);
        assert_eq!(config("[limits]\ntail_lines = 5\n").limits().wake_ups_per_message, 2);
        assert_eq!(
            config("[limits]\nwake_ups_per_message = 7\n")
                .limits()
                .wake_ups_per_message,
            7
        );
        assert_eq!(
            config("[limits]\nwake_ups_per_message = 0\n")
                .limits()
                .wake_ups_per_message,
            0
        );
    }

    #[test]
    fn an_agent_has_one_run_at_a_time_unless_the_limits_say_otherwise() {
        assert_eq!(config("").limits().runs_per_agent, 1);
        assert_eq!(config("").limits().runs_per_worker, 1);
        assert_eq!(config("[limits]\nruns_per_agent = 0\n").limits().runs_per_agent, 0);
        assert_eq!(config("[limits]\nruns_per_agent = 2\n").limits().runs_per_agent, 2);
        assert_eq!(config("[limits]\nruns_per_worker = 3\n").limits().runs_per_worker, 3);
    }

    #[test]
    fn a_round_has_no_limit_unless_the_limits_give_one() {
        assert_eq!(config("").limits().round_minutes, 0);
        assert_eq!(config("[limits]\ntail_lines = 5\n").limits().round_minutes, 0);
        assert_eq!(config("[limits]\nround_minutes = 45\n").limits().round_minutes, 45);
        assert_eq!(config("[limits]\nround_minutes = 0\n").limits().round_minutes, 0);
    }

    #[test]
    fn idle_run_minutes_defaults_to_5_and_reads_0() {
        assert_eq!(config("").limits().idle_run_minutes, 5);
        assert_eq!(config("[limits]\ntail_lines = 5\n").limits().idle_run_minutes, 5);
        assert_eq!(
            config("[limits]\nidle_run_minutes = 12\n").limits().idle_run_minutes,
            12
        );
        assert_eq!(config("[limits]\nidle_run_minutes = 0\n").limits().idle_run_minutes, 0);
    }

    #[test]
    fn lead_shift_minutes_bounds() {
        assert_eq!(config("").limits().lead_shift_minutes, 0);
        for minutes in [0, 1, 1440] {
            assert_eq!(
                config(&format!("[limits]\nlead_shift_minutes = {minutes}\n"))
                    .limits()
                    .lead_shift_minutes,
                minutes
            );
        }
        let error = format!("{:?}", failure("[limits]\nlead_shift_minutes = 1441\n"));
        assert!(error.contains("lead_shift_minutes"), "{error}");
        assert!(error.contains('0') && error.contains("1440"), "{error}");
    }

    #[test]
    fn a_negative_round_limit_is_refused_with_the_line_of_the_value() {
        let text = "[limits]\nround_minutes = -5\n";
        assert_eq!(error_line(text, &failure(text)), Some(2));
    }

    #[test]
    fn a_negative_number_of_wake_ups_is_refused_with_the_line_of_the_value() {
        let text = "[limits]\nwake_ups_per_message = -1\n";
        assert_eq!(error_line(text, &failure(text)), Some(2));
    }

    #[test]
    fn capabilities_syntax_validation_and_old_config_default() {
        // 1. Old configuration without capabilities defaults to empty list
        let text = "[agents.claude-1]\ncli = \"claude\"\n\n[tiers]\nnormal = [\"claude-1\"]\n";
        let cfg = Config::from_toml_str(text).unwrap();
        assert_eq!(
            cfg.agent(&"claude-1".parse().unwrap()).unwrap().capabilities,
            Vec::<String>::new()
        );

        // 2. Valid capabilities in all namespaces
        let valid_text = "[agents.w-1]\ncli = \"claude\"\ncapabilities = [\"os:linux\", \"arch:arm64\", \"build:rust\", \"test:unit_go\", \"hw:rp2350\", \"net:tailscale\"]\n\n[tiers]\nnormal = []\nworkers = [\"w-1\"]\n";
        let valid_cfg = Config::from_toml_str(valid_text).unwrap();
        assert_eq!(
            valid_cfg.agent(&"w-1".parse().unwrap()).unwrap().capabilities,
            vec![
                "os:linux",
                "arch:arm64",
                "build:rust",
                "test:unit_go",
                "hw:rp2350",
                "net:tailscale"
            ]
        );

        // 3. Invalid capability syntax checks
        let invalid_cases = [
            ("empty", ""),
            ("no colon", "rust"),
            ("unknown namespace", "gpu:rtx4090"),
            ("empty value", "build:"),
            ("whitespace in value", "build:rust 1.80"),
            ("invalid char in value", "build:rust@1"),
            ("uppercase in value", "os:Linux"),
        ];
        for (label, cap) in invalid_cases {
            let invalid_text = format!(
                "[agents.w-1]\ncli = \"claude\"\ncapabilities = [\"{cap}\"]\n\n[tiers]\nnormal = []\nworkers = [\"w-1\"]\n"
            );
            let err = Config::from_toml_str(&invalid_text).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidCapability { ref capability, .. } if capability == cap),
                "case {label} for capability {cap:?} did not fail with InvalidCapability: {err:?}"
            );
        }
    }
}
