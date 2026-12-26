//! The checks a repository's rules file lists for the lifecycle and pull-request stages.

use std::collections::HashSet;
use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{CommandLine, InvalidValue, Minutes, RulesFileName, ValueRule, check_text, text_value};

/// Longest check name, in bytes.
const MAX_CHECK_NAME_LEN: usize = 40;

/// Most checks one stage may list.
const MAX_STAGE_CHECKS: usize = 10;
/// Most shared device resources one stage check may need.
const MAX_STAGE_CHECK_NEEDS: usize = 4;

/// Longest timeout of one stage check, in minutes.
const MAX_STAGE_CHECK_TIMEOUT_MINUTES: u32 = 240;

/// Timeout of one stage check when `timeout_minutes` is absent, as a nonzero count.
const DEFAULT_STAGE_CHECK_TIMEOUT: NonZeroU32 = NonZeroU32::new(10).unwrap();

/// `every_minutes` of an observed stage check when absent, in minutes.
const DEFAULT_STAGE_CHECK_EVERY_MINUTES: NonZeroU32 = NonZeroU32::new(5).unwrap();

/// Longest `observe_minutes` of an observed stage check, in minutes.
const MAX_OBSERVE_MINUTES: u32 = 1440;

/// Longest `every_minutes` of an observed stage check, in minutes.
const MAX_EVERY_MINUTES: u32 = 60;

/// `retry_minutes` of `[repo.stages]` when absent, in minutes.
const DEFAULT_RETRY_MINUTES: i64 = 10;

/// Longest `retry_minutes` of `[repo.stages]`, in minutes.
const MAX_RETRY_MINUTES: u32 = 1440;

/// What a failed stage check does: tell the human, ask the human, or start a follow-up task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnFail {
    /// Tell the human once.
    Notify,
    /// Ask the human in the lead's questions file.
    AskHuman,
    /// Start a follow-up task with the file named by `follow_up`.
    FollowUpTask,
}

/// A stage at which a repository's rules file lists checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageName {
    /// Checks run on the base branch before a task starts.
    BeforeTaskStarts,
    /// Checks run inside every gate, after `[repo] gate` passed.
    BeforePrPublished,
    /// Checks run right after a pull request is opened or a fix pass is pushed.
    AfterPrPublished,
    /// Checks run right before the GitHub merge.
    BeforePrMerged,
    /// Checks run right after the merge.
    AfterPrMerged,
    /// Checks run on the base branch before a task closes.
    BeforeTaskCloses,
}

impl StageName {
    /// All six stages, in the order of a task's life.
    pub const ALL: [Self; 6] = [
        Self::BeforeTaskStarts,
        Self::BeforePrPublished,
        Self::AfterPrPublished,
        Self::BeforePrMerged,
        Self::AfterPrMerged,
        Self::BeforeTaskCloses,
    ];

    /// The key of this stage in `[repo.stages]`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BeforeTaskStarts => "before_task_starts",
            Self::BeforePrPublished => "before_pr_published",
            Self::AfterPrPublished => "after_pr_published",
            Self::BeforePrMerged => "before_pr_merged",
            Self::AfterPrMerged => "after_pr_merged",
            Self::BeforeTaskCloses => "before_task_closes",
        }
    }

    /// The `on_fail` of a check in this stage when the rules file sets none: `ask_human` in `before_task_closes`,
    /// `notify` in the other stages.
    #[must_use]
    pub const fn default_on_fail(self) -> OnFail {
        match self {
            Self::BeforeTaskCloses => OnFail::AskHuman,
            Self::BeforeTaskStarts
            | Self::BeforePrPublished
            | Self::AfterPrPublished
            | Self::BeforePrMerged
            | Self::AfterPrMerged => OnFail::Notify,
        }
    }
}

/// Name of a check in a stage of a pull request's rules file: 1 to 40 characters of `a-z`, `0-9` and `-`, starting
/// with a letter or digit.
///
/// Refused, with the [`ValueRule`] it breaks: the empty text, a longer one, a `-` first and any other character.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct CheckName(String);

/// Checks that `text` is a valid stage check name.
fn check_check_name(text: &str) -> Result<(), InvalidValue> {
    check_text("check `name`", text, MAX_CHECK_NAME_LEN, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
    })?;
    if text.starts_with('-') {
        return Err(InvalidValue {
            what: "check `name`",
            value: text.to_owned(),
            rule: ValueRule::StartsWithHyphen,
        });
    }
    Ok(())
}

/// Keeps a check name as it is.
fn keep_check_name(text: String) -> String {
    text
}

text_value!(CheckName, check_check_name, keep_check_name);

/// `retry_minutes` of `[repo.stages]` when absent, as a nonzero count.
const DEFAULT_STAGES_RETRY_MINUTES: NonZeroU32 = NonZeroU32::new(10).unwrap();

/// Why the checks of `[repo.stages]` are refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum InvalidStages {
    /// A check's `timeout_minutes` is outside 1 to 240.
    #[error("`timeout_minutes` in a [repo.stages] check must be from 1 to 240, not {value}")]
    Timeout {
        /// The refused number of minutes.
        value: i64,
    },
    /// A stage lists two checks with the same `name`.
    #[error("stage `{stage}` lists the check `name` {name:?} twice")]
    DuplicateName {
        /// The key of the stage that repeats the name.
        stage: &'static str,
        /// The repeated check name.
        name: CheckName,
    },
    /// A stage lists more checks than allowed.
    #[error("stage `{stage}` has {count} checks, at most {max} allowed")]
    TooMany {
        /// The key of the stage with too many checks.
        stage: &'static str,
        /// How many checks the stage lists.
        count: usize,
        /// The most checks one stage may list.
        max: usize,
    },
    /// `retry_minutes` is outside 1 to 1440.
    #[error("`retry_minutes` in [repo.stages] must be from 1 to 1440, not {value}")]
    Retry {
        /// The refused number of minutes.
        value: i64,
    },
    /// `wait` is set outside `before_task_starts`.
    #[error("key `wait` in [repo.stages] `{stage}` is allowed only in `before_task_starts`")]
    WaitNotAllowed {
        /// The key of the stage that sets `wait`.
        stage: &'static str,
    },
    /// `on_fail` is set outside `before_task_closes` and `after_pr_merged`.
    #[error("key `on_fail` in [repo.stages] `{stage}` is allowed only in `before_task_closes` and `after_pr_merged`")]
    OnFailNotAllowed {
        /// The key of the stage that sets `on_fail`.
        stage: &'static str,
    },
    /// `token` is set outside `before_task_closes` and `after_pr_merged`.
    #[error("key `token` in [repo.stages] `{stage}` is allowed only in `before_task_closes` and `after_pr_merged`")]
    TokenNotAllowed {
        /// The key of the stage that sets `token`.
        stage: &'static str,
    },
    /// `follow_up` is set without `on_fail = "follow_up_task"`.
    #[error("key `follow_up` in [repo.stages] `{stage}` requires `on_fail = \"follow_up_task\"`")]
    FollowUpWithoutOnFail {
        /// The key of the stage that sets `follow_up`.
        stage: &'static str,
    },
    /// `on_fail = "follow_up_task"` is set without `follow_up`.
    #[error("`on_fail = \"follow_up_task\"` in [repo.stages] `{stage}` requires `follow_up`")]
    MissingFollowUp {
        /// The key of the stage that sets `on_fail`.
        stage: &'static str,
    },
    /// `checklist` is set without `kind = "agent"`.
    #[error("check `{name}` of [repo.stages] `{stage}` sets `checklist` without `kind = \"agent\"`")]
    ChecklistWithoutAgentKind {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
    },
    /// `kind = "agent"` is set without `checklist`.
    #[error("check `{name}` of [repo.stages] `{stage}` sets `kind = \"agent\"` without `checklist`")]
    AgentKindWithoutChecklist {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
    },
    /// `kind = "agent"` is combined with a command-only key.
    #[error(
        "check `{name}` of [repo.stages] `{stage}` sets `kind = \"agent\"` with `{key}`; an agent check runs no command"
    )]
    AgentKindWithCommandKey {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
        /// The command-only key that is set.
        key: &'static str,
    },
    /// `kind = "agent"` is set in a stage that runs before the task starts or the pull request is published.
    #[error(
        "check `{name}` of [repo.stages] `{stage}` sets `kind = \"agent\"`, allowed only in `after_pr_published`, `before_pr_merged`, `after_pr_merged` and `before_task_closes`"
    )]
    AgentKindNotAllowed {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
    },
    /// The `kind` of a check is neither `"command"` nor `"agent"`.
    #[error(
        "check `{name}` of [repo.stages] `{stage}` has the unknown `kind` \"{value}\"; expected \"command\" or \"agent\""
    )]
    UnknownKind {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
        /// The refused value of `kind`.
        value: String,
    },
    /// A command check sets no `run`.
    #[error("check `{name}` of [repo.stages] `{stage}` sets no `run`; a command check needs one")]
    CommandWithoutRun {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
    },
    /// `needs` is set in `before_pr_published`, which runs inside the gate's own process.
    #[error("check `{name}` of [repo.stages] `{stage}` sets `needs`; `before_pr_published` cannot take shared devices")]
    NeedsNotAllowed {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
    },
    /// `needs` is empty or names more resources than allowed.
    #[error("check `{name}` of [repo.stages] `{stage}` sets `needs` with {count} resources, must be 1 to {max}")]
    NeedsCount {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
        /// How many resources `needs` lists.
        count: usize,
        /// The most resources one check may need.
        max: usize,
    },
    /// `needs` lists the same resource name twice.
    #[error("check `{name}` of [repo.stages] `{stage}` lists resource `{resource}` twice in `needs`")]
    DuplicateNeed {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The name of the check.
        name: CheckName,
        /// The repeated resource name.
        resource: CheckName,
    },
    /// Observation keys are set where they cannot be used or outside their bounds.
    #[error("{message}")]
    Observation {
        /// What is wrong with the observation keys.
        message: String,
    },
}

/// How a stage check is judged: by the exit code of its command, or by an agent's answer to a checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckKind {
    /// A command line run in the verification checkout; exit code 0 passes.
    Command {
        /// The command line run in the verification checkout.
        run: CommandLine,
    },
    /// A checklist handed to an agent, which answers pass or fail; not run yet, the checks are read for a later
    /// version.
    Agent {
        /// The file under `rules/<repo>/` whose text is the checklist.
        checklist: RulesFileName,
    },
}

/// One check of a stage: a command judged by its exit code, or an agent judged by its answer to a checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageCheck {
    /// The name of the check, unique within its stage.
    name: CheckName,
    /// Whether the check is a command or an agent check, and what it needs.
    kind: CheckKind,
    /// How long the check may run before it is stopped and counts as failed.
    timeout: Minutes,
    /// Whether a failed start check holds the team instead of refusing `agent run`.
    wait: bool,
    /// What a failed check does.
    on_fail: OnFail,
    /// The file under `rules/<repo>/` whose text is the follow-up task.
    follow_up: Option<RulesFileName>,
    /// The name of the token in `[stage_tokens]` of `secrets.toml` the check receives as `AGENT_STAGE_TOKEN`.
    token: Option<CheckName>,
    /// Shared device resources this command check must hold while it runs, in name order.
    needs: Vec<CheckName>,
    /// How long an observed command check may keep failing before it times out; `None` for a check that runs once.
    observe_minutes: Option<Minutes>,
    /// How long to wait after a failed try before an observed command check is tried again.
    every_minutes: Minutes,
}

impl<'de> Deserialize<'de> for StageCheck {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawStageCheck::deserialize(deserializer)?;
        build_stage_check(StageName::AfterPrMerged, raw).map_err(serde::de::Error::custom)
    }
}

impl StageCheck {
    /// A check of a task list's `## Acceptance` section: `sh -c <command>`, the default timeout and
    /// `on_fail = "ask_human"`.
    ///
    /// # Errors
    /// [`InvalidValue`] when the command is empty or cannot be run.
    pub(crate) fn task_check(name: CheckName, command: &str) -> Result<Self, InvalidValue> {
        if command.is_empty() {
            return Err(InvalidValue {
                what: "acceptance check command",
                value: String::new(),
                rule: ValueRule::Empty,
            });
        }
        Ok(Self {
            name,
            kind: CheckKind::Command {
                run: CommandLine::shell_script(command)?,
            },
            timeout: Minutes::literal(DEFAULT_STAGE_CHECK_TIMEOUT),
            wait: false,
            on_fail: OnFail::AskHuman,
            follow_up: None,
            token: None,
            needs: Vec::new(),
            observe_minutes: None,
            every_minutes: Minutes::literal(DEFAULT_STAGE_CHECK_EVERY_MINUTES),
        })
    }

    /// The check's name, unique within its stage.
    #[must_use]
    pub fn name(&self) -> &CheckName {
        &self.name
    }

    /// The check's kind: the command it runs, or the checklist an agent answers.
    #[must_use]
    pub fn kind(&self) -> &CheckKind {
        &self.kind
    }

    /// The command line of a command check, or `None` for an agent check.
    #[must_use]
    pub fn run(&self) -> Option<&CommandLine> {
        match &self.kind {
            CheckKind::Command { run } => Some(run),
            CheckKind::Agent { .. } => None,
        }
    }

    /// The file under `rules/<repo>/` whose text is the checklist of an agent check, or `None` for a command check.
    #[must_use]
    pub fn checklist(&self) -> Option<&RulesFileName> {
        match &self.kind {
            CheckKind::Agent { checklist } => Some(checklist),
            CheckKind::Command { .. } => None,
        }
    }

    /// Whether this is an agent check, judged by an agent against a checklist, rather than a command.
    #[must_use]
    pub fn is_agent(&self) -> bool {
        matches!(&self.kind, CheckKind::Agent { .. })
    }

    /// How long the check may run before it is stopped and counts as failed.
    #[must_use]
    pub fn timeout(&self) -> Minutes {
        self.timeout
    }

    /// Whether a failed `before_task_starts` check holds the team instead of refusing `agent run`.
    #[must_use]
    pub fn wait(&self) -> bool {
        self.wait
    }

    /// What a failed check does.
    #[must_use]
    pub fn on_fail(&self) -> OnFail {
        self.on_fail
    }

    /// The file under `rules/<repo>/` whose text is the follow-up task, when `on_fail` is `follow_up_task`.
    #[must_use]
    pub fn follow_up(&self) -> Option<&RulesFileName> {
        self.follow_up.as_ref()
    }

    /// The name of the stage token in `[stage_tokens]` of `secrets.toml`, when the check names one.
    #[must_use]
    pub fn token(&self) -> Option<&CheckName> {
        self.token.as_ref()
    }

    /// The shared device resources this command check must hold while it runs, in name order.
    #[must_use]
    pub fn needs(&self) -> &[CheckName] {
        &self.needs
    }

    /// How long an observed command check may keep failing before it times out; `None` for a check that runs once.
    #[must_use]
    pub fn observe_minutes(&self) -> Option<Minutes> {
        self.observe_minutes
    }

    /// How long to wait after a failed try before an observed command check is tried again.
    #[must_use]
    pub fn every_minutes(&self) -> Minutes {
        self.every_minutes
    }
}

/// The `kind` key of a check as the rules file spells it, before it is interpreted. A value that is neither `command`
/// nor `agent` is kept so that the load can refuse it naming the value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum RawCheckKind {
    /// `kind = "command"`, or no `kind` key: judged by the exit code of its `run` command.
    #[default]
    Command,
    /// `kind = "agent"`: judged by an agent's answer to a `checklist`.
    Agent,
    /// Any other value, kept to be refused with the value in the message.
    Other(String),
}

impl<'de> Deserialize<'de> for RawCheckKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "command" => Self::Command,
            "agent" => Self::Agent,
            _ => Self::Other(value),
        })
    }
}

/// One check as the rules file spells it, before the stage and bounds are checked.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStageCheck {
    /// The `name` key.
    name: CheckName,
    /// The `kind` key: `"command"` (the default, judged by its exit code) or `"agent"`.
    #[serde(default)]
    kind: RawCheckKind,
    /// The `run` command line of a command check; required with `kind = "command"`.
    #[serde(default)]
    run: Option<CommandLine>,
    /// The `checklist` file of an agent check under `rules/<repo>/`; required with `kind = "agent"`.
    #[serde(default)]
    checklist: Option<RulesFileName>,
    /// The `timeout_minutes` key; ten minutes when absent.
    #[serde(default = "default_stage_check_timeout")]
    timeout_minutes: i64,
    /// The `wait` key; present only in `before_task_starts`.
    #[serde(default)]
    wait: Option<bool>,
    /// The `on_fail` key; present only in `before_task_closes` and `after_pr_merged`.
    #[serde(default)]
    on_fail: Option<OnFail>,
    /// The `follow_up` key; required with `on_fail = "follow_up_task"`.
    #[serde(default)]
    follow_up: Option<RulesFileName>,
    /// The `token` key; names a token of `[stage_tokens]` in `secrets.toml`.
    #[serde(default)]
    token: Option<CheckName>,
    /// The `needs` key: 1 to 4 shared device resource names; allowed on command checks outside `before_pr_published`.
    #[serde(default)]
    needs: Option<Vec<CheckName>>,
    /// The `observe_minutes` key of an observed command check.
    #[serde(default)]
    observe_minutes: Option<i64>,
    /// The `every_minutes` key of an observed command check.
    #[serde(default)]
    every_minutes: Option<i64>,
}

/// The default of `timeout_minutes` in a stage check.
fn default_stage_check_timeout() -> i64 {
    i64::from(DEFAULT_STAGE_CHECK_TIMEOUT.get())
}

/// The default of `retry_minutes` in `[repo.stages]`.
const fn default_retry_minutes() -> i64 {
    DEFAULT_RETRY_MINUTES
}

/// The default of `task_checks` in `[repo.stages]`.
const fn default_task_checks() -> bool {
    true
}

/// Parses an observation key of the check `name` of `stage`: a whole number of minutes from 1 to `max`.
fn observation_minutes(
    stage: StageName,
    name: &CheckName,
    key: &'static str,
    value: i64,
    max: u32,
) -> Result<Minutes, InvalidStages> {
    let minutes = (1..=i64::from(max))
        .contains(&value)
        .then(|| u32::try_from(value).ok().and_then(NonZeroU32::new))
        .flatten()
        .ok_or_else(|| InvalidStages::Observation {
            message: format!(
                "check `{name}` of [repo.stages] `{}`: `{key}` must be from 1 to {max}, not {value}",
                stage.as_str()
            ),
        })?;
    Ok(Minutes::literal(minutes))
}

/// Builds the observation settings of the check `name` of `stage`, refusing the keys on an agent check or outside the
/// two stages that observe command checks, `every_minutes` without `observe_minutes`, and values outside their bounds.
fn build_observation(
    stage: StageName,
    name: &CheckName,
    kind: &CheckKind,
    observe_minutes: Option<i64>,
    every_minutes: Option<i64>,
) -> Result<Option<(Minutes, Minutes)>, InvalidStages> {
    if (observe_minutes.is_some() || every_minutes.is_some())
        && (matches!(kind, CheckKind::Agent { .. })
            || !matches!(stage, StageName::AfterPrMerged | StageName::BeforeTaskCloses))
    {
        return Err(InvalidStages::Observation {
            message: format!(
                "check `{name}` of [repo.stages] `{}` sets `observe_minutes` or `every_minutes`; observation checks are command checks of `after_pr_merged` and `before_task_closes` only",
                stage.as_str()
            ),
        });
    }
    if every_minutes.is_some() && observe_minutes.is_none() {
        return Err(InvalidStages::Observation {
            message: format!(
                "check `{name}` of [repo.stages] `{}` sets `every_minutes` without `observe_minutes`",
                stage.as_str()
            ),
        });
    }
    let Some(minutes) = observe_minutes else {
        return Ok(None);
    };
    let observe = observation_minutes(stage, name, "observe_minutes", minutes, MAX_OBSERVE_MINUTES)?;
    let every_minutes = every_minutes.unwrap_or(i64::from(DEFAULT_STAGE_CHECK_EVERY_MINUTES.get()));
    let every = observation_minutes(stage, name, "every_minutes", every_minutes, MAX_EVERY_MINUTES)?;
    Ok(Some((observe, every)))
}

/// Builds the check of `stage` from its raw fields, refusing an agent check where it cannot run yet.
fn build_stage_check(stage: StageName, raw: RawStageCheck) -> Result<StageCheck, InvalidStages> {
    let RawStageCheck {
        name,
        kind,
        run,
        checklist,
        timeout_minutes,
        wait,
        on_fail,
        follow_up,
        token,
        needs,
        observe_minutes,
        every_minutes,
    } = raw;
    let stage_key = stage.as_str();
    let kind = match kind {
        RawCheckKind::Command => {
            if checklist.is_some() {
                return Err(InvalidStages::ChecklistWithoutAgentKind { stage: stage_key, name });
            }
            let Some(run) = run else {
                return Err(InvalidStages::CommandWithoutRun { stage: stage_key, name });
            };
            CheckKind::Command { run }
        }
        RawCheckKind::Agent => {
            for (key, present) in [
                ("run", run.is_some()),
                ("wait", wait.is_some()),
                ("token", token.is_some()),
                ("needs", needs.is_some()),
            ] {
                if present {
                    return Err(InvalidStages::AgentKindWithCommandKey {
                        stage: stage_key,
                        name,
                        key,
                    });
                }
            }
            if matches!(stage, StageName::BeforeTaskStarts | StageName::BeforePrPublished) {
                return Err(InvalidStages::AgentKindNotAllowed { stage: stage_key, name });
            }
            let Some(checklist) = checklist else {
                return Err(InvalidStages::AgentKindWithoutChecklist { stage: stage_key, name });
            };
            CheckKind::Agent { checklist }
        }
        RawCheckKind::Other(value) => {
            return Err(InvalidStages::UnknownKind {
                stage: stage_key,
                name,
                value,
            });
        }
    };
    let needs = build_needs(stage, &name, needs)?;
    let (observe_minutes, every_minutes) = match build_observation(stage, &name, &kind, observe_minutes, every_minutes)?
    {
        Some((observe, every)) => (Some(observe), every),
        None => (None, Minutes::literal(DEFAULT_STAGE_CHECK_EVERY_MINUTES)),
    };
    if wait.is_some() && stage != StageName::BeforeTaskStarts {
        return Err(InvalidStages::WaitNotAllowed { stage: stage_key });
    }
    if on_fail.is_some() && !matches!(stage, StageName::BeforeTaskCloses | StageName::AfterPrMerged) {
        return Err(InvalidStages::OnFailNotAllowed { stage: stage_key });
    }
    if token.is_some() && !matches!(stage, StageName::BeforeTaskCloses | StageName::AfterPrMerged) {
        return Err(InvalidStages::TokenNotAllowed { stage: stage_key });
    }
    let on_fail = on_fail.unwrap_or(stage.default_on_fail());
    if follow_up.is_some() && on_fail != OnFail::FollowUpTask {
        return Err(InvalidStages::FollowUpWithoutOnFail { stage: stage_key });
    }
    if on_fail == OnFail::FollowUpTask && follow_up.is_none() {
        return Err(InvalidStages::MissingFollowUp { stage: stage_key });
    }
    let timeout = stage_check_timeout(timeout_minutes)?;
    Ok(StageCheck {
        name,
        kind,
        timeout,
        wait: wait.unwrap_or(false),
        on_fail,
        follow_up,
        token,
        needs,
        observe_minutes,
        every_minutes,
    })
}

/// The validated timeout of a stage check, refusing a value outside 1 to 240 minutes.
fn stage_check_timeout(timeout_minutes: i64) -> Result<Minutes, InvalidStages> {
    if !(1..=i64::from(MAX_STAGE_CHECK_TIMEOUT_MINUTES)).contains(&timeout_minutes) {
        return Err(InvalidStages::Timeout { value: timeout_minutes });
    }
    let Ok(timeout) = u32::try_from(timeout_minutes) else {
        return Err(InvalidStages::Timeout { value: timeout_minutes });
    };
    let timeout = NonZeroU32::new(timeout).ok_or(InvalidStages::Timeout { value: timeout_minutes })?;
    Ok(Minutes::literal(timeout))
}

/// Validates the `needs` resource list of a command check and sorts it in name order.
fn build_needs(
    stage: StageName,
    name: &CheckName,
    needs: Option<Vec<CheckName>>,
) -> Result<Vec<CheckName>, InvalidStages> {
    let Some(mut list) = needs else {
        return Ok(Vec::new());
    };
    let stage_key = stage.as_str();
    if stage == StageName::BeforePrPublished {
        return Err(InvalidStages::NeedsNotAllowed {
            stage: stage_key,
            name: name.clone(),
        });
    }
    if list.is_empty() || list.len() > MAX_STAGE_CHECK_NEEDS {
        return Err(InvalidStages::NeedsCount {
            stage: stage_key,
            name: name.clone(),
            count: list.len(),
            max: MAX_STAGE_CHECK_NEEDS,
        });
    }
    let mut seen = HashSet::with_capacity(list.len());
    for resource in &list {
        if !seen.insert(resource) {
            return Err(InvalidStages::DuplicateNeed {
                stage: stage_key,
                name: name.clone(),
                resource: resource.clone(),
            });
        }
    }
    list.sort();
    Ok(list)
}

/// The stage lists and keys as the rules file spells them, before the checks are validated together.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawStages {
    /// Checks run on the base branch before a task starts.
    before_task_starts: Vec<RawStageCheck>,
    /// Checks run inside every gate, after `[repo] gate` passed.
    before_pr_published: Vec<RawStageCheck>,
    /// Checks run right after a pull request is opened or a fix pass is pushed.
    after_pr_published: Vec<RawStageCheck>,
    /// Checks run right before the GitHub merge.
    before_pr_merged: Vec<RawStageCheck>,
    /// Checks run right after the merge.
    after_pr_merged: Vec<RawStageCheck>,
    /// Checks run on the base branch before a task closes.
    before_task_closes: Vec<RawStageCheck>,
    /// How often a waiting start and a failed acceptance are tried again, in minutes.
    #[serde(default = "default_retry_minutes")]
    retry_minutes: i64,
    /// Whether a task file's `## Acceptance` section may add checks.
    #[serde(default = "default_task_checks")]
    task_checks: bool,
}

/// The checks a repository's rules file lists for the six stages; each list is empty by default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawStages")]
pub struct Stages {
    /// Checks run on the base branch before a task starts.
    before_task_starts: Vec<StageCheck>,
    /// Checks run inside every gate, after `[repo] gate` passed.
    before_pr_published: Vec<StageCheck>,
    /// Checks run right after a pull request is opened or a fix pass is pushed.
    after_pr_published: Vec<StageCheck>,
    /// Checks run right before the GitHub merge.
    before_pr_merged: Vec<StageCheck>,
    /// Checks run right after the merge.
    after_pr_merged: Vec<StageCheck>,
    /// Checks run on the base branch before a task closes.
    before_task_closes: Vec<StageCheck>,
    /// How often a waiting start and a failed acceptance are tried again.
    retry: Minutes,
    /// Whether a task file's `## Acceptance` section may add checks.
    task_checks: bool,
}

impl Default for Stages {
    fn default() -> Self {
        Self {
            before_task_starts: Vec::new(),
            before_pr_published: Vec::new(),
            after_pr_published: Vec::new(),
            before_pr_merged: Vec::new(),
            after_pr_merged: Vec::new(),
            before_task_closes: Vec::new(),
            retry: Minutes::literal(DEFAULT_STAGES_RETRY_MINUTES),
            task_checks: true,
        }
    }
}

impl TryFrom<RawStages> for Stages {
    type Error = InvalidStages;

    fn try_from(raw: RawStages) -> Result<Self, Self::Error> {
        let RawStages {
            before_task_starts,
            before_pr_published,
            after_pr_published,
            before_pr_merged,
            after_pr_merged,
            before_task_closes,
            retry_minutes,
            task_checks,
        } = raw;
        if !(1..=i64::from(MAX_RETRY_MINUTES)).contains(&retry_minutes) {
            return Err(InvalidStages::Retry { value: retry_minutes });
        }
        let Ok(retry) = u32::try_from(retry_minutes) else {
            return Err(InvalidStages::Retry { value: retry_minutes });
        };
        let retry = NonZeroU32::new(retry).ok_or(InvalidStages::Retry { value: retry_minutes })?;
        Ok(Self {
            before_task_starts: build_checks(StageName::BeforeTaskStarts, before_task_starts)?,
            before_pr_published: build_checks(StageName::BeforePrPublished, before_pr_published)?,
            after_pr_published: build_checks(StageName::AfterPrPublished, after_pr_published)?,
            before_pr_merged: build_checks(StageName::BeforePrMerged, before_pr_merged)?,
            after_pr_merged: build_checks(StageName::AfterPrMerged, after_pr_merged)?,
            before_task_closes: build_checks(StageName::BeforeTaskCloses, before_task_closes)?,
            retry: Minutes::literal(retry),
            task_checks,
        })
    }
}

/// Builds and checks the checks of `stage`.
fn build_checks(stage: StageName, checks: Vec<RawStageCheck>) -> Result<Vec<StageCheck>, InvalidStages> {
    if checks.len() > MAX_STAGE_CHECKS {
        return Err(InvalidStages::TooMany {
            stage: stage.as_str(),
            count: checks.len(),
            max: MAX_STAGE_CHECKS,
        });
    }
    let mut built = Vec::with_capacity(checks.len());
    for raw in checks {
        built.push(build_stage_check(stage, raw)?);
    }
    let mut seen = HashSet::with_capacity(built.len());
    for check in &built {
        if !seen.insert(check.name()) {
            return Err(InvalidStages::DuplicateName {
                stage: stage.as_str(),
                name: check.name().clone(),
            });
        }
    }
    Ok(built)
}

impl Stages {
    /// The checks of `stage`, in the order the rules file lists them.
    #[must_use]
    pub fn checks(&self, stage: StageName) -> &[StageCheck] {
        match stage {
            StageName::BeforeTaskStarts => &self.before_task_starts,
            StageName::BeforePrPublished => &self.before_pr_published,
            StageName::AfterPrPublished => &self.after_pr_published,
            StageName::BeforePrMerged => &self.before_pr_merged,
            StageName::AfterPrMerged => &self.after_pr_merged,
            StageName::BeforeTaskCloses => &self.before_task_closes,
        }
    }

    /// All six stages with their checks, in the order of a task's life.
    pub fn iter(&self) -> impl Iterator<Item = (StageName, &[StageCheck])> + '_ {
        StageName::ALL.into_iter().map(|stage| (stage, self.checks(stage)))
    }

    /// The checks of `stage` a stage job can run: an agent check is read and validated at start, but it is not run yet,
    /// so it is left out and the stage settles as if it had not been configured.
    #[must_use]
    pub fn command_checks(&self, stage: StageName) -> Vec<StageCheck> {
        self.checks(stage)
            .iter()
            .filter(|check| !check.is_agent())
            .cloned()
            .collect()
    }

    /// How often a waiting start and a failed acceptance are tried again.
    #[must_use]
    pub fn retry(&self) -> Minutes {
        self.retry
    }

    /// Whether a task file's `## Acceptance` section may add checks.
    #[must_use]
    pub fn task_checks(&self) -> bool {
        self.task_checks
    }
}
