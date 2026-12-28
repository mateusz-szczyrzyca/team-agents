//! The rules of a project in `AGENTS_HOME/rules/<repo>.toml`, laid over `agents.toml` key by key.
//!
//! The effective configuration of a repository is `agents.toml` with its rules laid over it; the global
//! configuration gets every rules file's `[repo]` over its `[repos.<repo>]` entry.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::de::Error as _;
use toml::{Table, Value};

use super::{
    CheckName, Config, ConfigError, DevicePath, MAX_CONFIG_BYTES, MAX_DEVICES, RawConfig, RepoName, Resource,
    Resources, Stages,
};

/// The single table of sections and keys a rules file may set, as `(section, project keys, machine-wide keys)`;
/// everything else stays machine-wide or is unknown.
const SECTION_RULES: &[(&str, &str, &str)] = &[
    (
        "repo",
        "release,base_branch,gate,gate_timeout_minutes,build_dirs,checks,publication,merge_method,prompts,stages,size_exclude,supervisor_documents",
        "",
    ),
    (
        "limits",
        "round_minutes,lead_shift_minutes,idle_team_minutes,idle_team_restarts,idle_run_minutes,max_turns,turn_limit_resumes,wake_ups_per_message,share_answer_minutes",
        "quota_pause_minutes,rate_limit_pause_minutes,tail_lines,runs_per_agent,runs_per_worker,run_memory_max_mib,run_cpu_percent,run_tasks_max",
    ),
    (
        "workers",
        "tries,seconds,wait_seconds,steps_per_task,step_wait_minutes,gate_triage,checklist_minutes",
        "judge_last,poor_percent",
    ),
    (
        "replacement",
        "new_sessions,mode,replacements,rejections,busy_after",
        "agents,limit_retries,limit_wait_minutes",
    ),
    ("security", "check,paths,document", "agents,level,reader_programs"),
    (
        "review",
        "allow_second_opinion_on_blocker,min_first_full_reviews,fix_passes,check_passes,replace_after_minutes",
        "",
    ),
    ("merge", "conflict_passes,investigator_pass", ""),
    ("publish", "tries", ""),
    ("plan", "roles,bounces,check_seconds,check_refuse", ""),
    ("split", "part_limit,corrections,unit", ""),
    ("findings", "keep_days,max_shown,max_chars", ""),
    ("commit_reminder", "lines,minutes,cut_after,context_percent", ""),
    ("serena", "remind_after", ""),
    ("session", "max_context", ""),
    ("restart", "session", ""),
    ("investigations", "answer_minutes", ""),
];
/// Top-level sections of `agents.toml` that stay machine-wide as a whole.
const MACHINE_WIDE: &str = "language,agents,investigators,supervisors,accounts,tiers,binaries,build,watchdog,disk,snapshot,git,github,notifications,questions,history,log,web,sandbox,verify,control,repos";
/// Keys of `[repo.checks]` a rules file may set: every key of `[repos.<repo>.checks]`.
const REPO_CHECKS_KEYS: &str =
    "test_paths,code_paths,protected_paths,commit_guard,versioned_dirs,worker_paths,worker_checklist";
/// Keys of `[repo.release]` a rules file may set: every key of `[repos.<repo>.release]`.
const REPO_RELEASE_KEYS: &str = "whatsnew,fragment,tags";
/// Keys of `[repo.prompts]` a rules file may set: every key of `[repos.<repo>.prompts]`.
const REPO_PROMPTS_KEYS: &str = "developer_rules,reviewer_rules";
/// Keys of `[repo.stages]` a rules file may set: the six stage lists and the two stage-wide keys.
const REPO_STAGES_KEYS: &str = "before_task_starts,before_pr_published,after_pr_published,before_pr_merged,after_pr_merged,before_task_closes,retry_minutes,task_checks";
/// Keys of `[repo.stages]` that list checks.
const STAGE_LIST_KEYS: &str =
    "before_task_starts,before_pr_published,after_pr_published,before_pr_merged,after_pr_merged,before_task_closes";
/// Keys of one check in `[repo.stages]`: its name and kind, the command or the checklist, and the shared bounds.
const STAGE_CHECK_KEYS: &str =
    "name,kind,run,checklist,timeout_minutes,wait,on_fail,follow_up,needs,observe_minutes,every_minutes,token";
/// Keys of one `[resources.NAME]` table.
const RESOURCE_KEYS: &str = "devices,hold_minutes,wait_minutes";
/// Default `hold_minutes` of a resource: the longest one holder keeps its device.
const DEFAULT_HOLD_MINUTES: u64 = 30;
/// Bounds of `hold_minutes`, in minutes.
const HOLD_MINUTES: RangeInclusive<u64> = 1..=240;
/// Default `wait_minutes` of a resource: the longest a caller waits in line.
const DEFAULT_WAIT_MINUTES: u64 = 60;
/// Bounds of `wait_minutes`, in minutes.
const WAIT_MINUTES: RangeInclusive<u64> = 1..=1440;

/// A validated rules file: the project sections and the `[repo]` table separated from each other.
#[derive(Debug)]
struct ValidatedRules {
    /// The project sections laid over the root of `agents.toml`.
    project: Table,
    /// The `[repo]` table laid over `[repos.<repo>]`.
    repo: Option<Table>,
    /// The `[resources.NAME]` tables of the file, each checked.
    resources: BTreeMap<CheckName, Resource>,
}

/// The global configuration and one effective configuration for every repository with a rules file.
#[derive(Debug, Clone)]
pub struct RepoConfigs {
    /// The global configuration, with every rules file's `[repo]` laid over its `[repos.<repo>]`.
    global: Config,
    /// The effective configuration of each repository that has a rules file.
    effective: BTreeMap<RepoName, Config>,
    /// The `[resources.NAME]` of every rules file, merged by name.
    resources: Resources,
}

impl RepoConfigs {
    /// The `[resources.NAME]` of every rules file, merged by name; empty when no rules file declares one.
    #[must_use]
    pub const fn resources(&self) -> &Resources {
        &self.resources
    }

    /// The global configuration, with every rules file's `[repo]` laid over its `[repos.<repo>]`.
    #[must_use]
    pub const fn global(&self) -> &Config {
        &self.global
    }

    /// The effective configuration of `repo`, or the global one when the repository has no rules file.
    #[must_use]
    pub fn get(&self, repo: &RepoName) -> &Config {
        self.effective.get(repo).unwrap_or(&self.global)
    }

    /// Consumes these configurations and returns the global configuration with every effective configuration attached
    /// for [`Config::repository_config`].
    #[must_use]
    pub fn into_config_with_effective(self) -> Config {
        let mut global = self.global;
        global.attach_repository_configs(self.effective, !self.resources.is_empty());
        global
    }
}

/// Parses `text` and lays the rules of `rules` over it.
///
/// # Errors
/// The errors of [`Config::from_toml_str`] and [`ConfigError::RulesMachineWide`], [`ConfigError::RulesTwice`],
/// [`ConfigError::RulesUnknownRepo`], [`ConfigError::RulesParse`] and [`ConfigError::RulesInvalid`].
pub(super) fn for_repos(text: &str, rules: &BTreeMap<RepoName, String>) -> Result<RepoConfigs, ConfigError> {
    if rules.is_empty() {
        return Ok(RepoConfigs {
            global: Config::from_toml_str(text)?,
            effective: BTreeMap::new(),
            resources: Resources::default(),
        });
    }
    if text.len() > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge {
            len: text.len(),
            max: MAX_CONFIG_BYTES,
        });
    }
    let base_table: Table = text.parse().map_err(ConfigError::Parse)?;
    super::refuse_repo_stages(&base_table)?;
    refuse_resources(&base_table)?;
    let mut parsed = Vec::with_capacity(rules.len());
    for (repo, text) in rules {
        let Some(base_repo) = base_repo_table(&base_table, repo) else {
            return Err(ConfigError::RulesUnknownRepo { repo: repo.clone() });
        };
        let validated = validate_rules(repo, text)?;
        if let Some(section) = &validated.repo {
            check_twice(repo, base_repo, section, "")?;
        }
        parsed.push((repo.clone(), validated));
    }
    validate_base(&base_table, &parsed)?;
    let resources = merge_resources(&parsed)?;
    let mut global_table = base_table;
    for (repo, validated) in &parsed {
        if let Some(section) = &validated.repo {
            overlay_repo_section(&mut global_table, repo, section)?;
        }
    }
    let mut global = parse_table(global_table.clone())?;
    global.supervisor_order = super::supervisor_order::from_source(text)?;
    let mut effective = BTreeMap::new();
    for (repo, validated) in &parsed {
        let mut table = global_table.clone();
        overlay(&mut table, &validated.project);
        let mut config = parse_rules_table(repo, table)?;
        config.supervisor_order.clone_from(&global.supervisor_order);
        effective.insert(repo.clone(), config);
    }
    Ok(RepoConfigs {
        global,
        effective,
        resources: Resources::from_merged(resources),
    })
}

/// Refuses a `resources` table in `agents.toml`: the resources are set only in the rules files.
fn refuse_resources(table: &Table) -> Result<(), ConfigError> {
    if table.contains_key("resources") {
        return Err(ConfigError::Parse(toml::de::Error::custom(
            "the resources are set only in rules/<repo>.toml",
        )));
    }
    Ok(())
}

/// Merges the resources of every rules file by name. A name is one lock, so a name that another rules file declares
/// with other devices stops the start, naming both files; the limits may differ, and the lock keeps the longest.
fn merge_resources(parsed: &[(RepoName, ValidatedRules)]) -> Result<BTreeMap<CheckName, Resource>, ConfigError> {
    let mut merged: BTreeMap<CheckName, (RepoName, Resource)> = BTreeMap::new();
    for (repo, validated) in parsed {
        for (name, resource) in &validated.resources {
            match merged.get_mut(name) {
                Some((first, existing)) => {
                    if existing.devices() != resource.devices() {
                        return Err(ConfigError::ResourcesDiffer {
                            name: name.clone(),
                            first: first.clone(),
                            second: repo.clone(),
                        });
                    }
                    *existing = existing.with_longest_limits(resource);
                }
                None => {
                    merged.insert(name.clone(), (repo.clone(), resource.clone()));
                }
            }
        }
    }
    Ok(merged
        .into_iter()
        .map(|(name, (_, resource))| (name, resource))
        .collect())
}

/// Validates `agents.toml` with placeholders for every required `[repo]` key the rules files supply, then validates
/// each `[repo]` overlay on that base so errors are attributed to the file that set the value.
fn validate_base(base_table: &Table, parsed: &[(RepoName, ValidatedRules)]) -> Result<(), ConfigError> {
    let mut filled = base_table.clone();
    for (repo, validated) in parsed {
        if let Some(section) = &validated.repo {
            fill_required_repo_keys(&mut filled, repo, section);
        }
    }
    parse_table(filled.clone())?;
    for (repo, validated) in parsed {
        if let Some(section) = &validated.repo {
            let mut temp = filled.clone();
            overlay_repo_section(&mut temp, repo, section)?;
            parse_rules_table(repo, temp)?;
        }
    }
    Ok(())
}
/// Parses and validates `table` with the existing configuration parser.
fn parse_table(table: Table) -> Result<Config, ConfigError> {
    table.try_into::<RawConfig>().map_err(ConfigError::Parse)?.validate()
}
/// Parses `table` for `repo`, attributing every configuration refusal to that rules file.
fn parse_rules_table(repo: &RepoName, table: Table) -> Result<Config, ConfigError> {
    parse_table(table).map_err(|error| match error {
        ConfigError::Parse(source) => rules_error(repo, source),
        other => ConfigError::RulesInvalid {
            repo: repo.clone(),
            source: Box::new(other),
        },
    })
}
/// Parses and validates one rules file of `repo`.
fn validate_rules(repo: &RepoName, text: &str) -> Result<ValidatedRules, ConfigError> {
    if text.len() > MAX_CONFIG_BYTES {
        return Err(ConfigError::RulesInvalid {
            repo: repo.clone(),
            source: Box::new(ConfigError::TooLarge {
                len: text.len(),
                max: MAX_CONFIG_BYTES,
            }),
        });
    }
    let mut table: Table = text.parse().map_err(|source| rules_error(repo, source))?;
    let resources = match table.remove("resources") {
        Some(Value::Table(section)) => parse_resources(repo, &section)?,
        Some(_) => return Err(rules_parse(repo, "`resources` must be a table".to_owned())),
        None => BTreeMap::new(),
    };
    validate_sections(repo, &table, &resources)?;
    let repo_section = match table.remove("repo") {
        Some(Value::Table(section)) => Some(section),
        Some(_) => return Err(rules_parse(repo, "`[repo]` must be a table".to_owned())),
        None => None,
    };
    Ok(ValidatedRules {
        project: table,
        repo: repo_section,
        resources,
    })
}
/// Reads the `[resources.NAME]` tables of a rules file, each with its name checked as a [`CheckName`].
fn parse_resources(repo: &RepoName, section: &Table) -> Result<BTreeMap<CheckName, Resource>, ConfigError> {
    let mut resources = BTreeMap::new();
    for (name, value) in section {
        let check_name = name
            .parse::<CheckName>()
            .map_err(|error| rules_parse(repo, format!("invalid resource name `{name}`: {error}")))?;
        let Some(table) = value.as_table() else {
            return Err(rules_parse(repo, format!("`[resources.{name}]` must be a table")));
        };
        resources.insert(check_name, parse_resource(repo, name, table)?);
    }
    Ok(resources)
}
/// Reads one `[resources.NAME]` table: `devices` with one to eight absolute paths, and the minutes with their defaults.
fn parse_resource(repo: &RepoName, name: &str, table: &Table) -> Result<Resource, ConfigError> {
    for key in table.keys() {
        if !listed(RESOURCE_KEYS, key) {
            return Err(rules_parse(
                repo,
                format!("unknown key `{key}` in `[resources.{name}]`"),
            ));
        }
    }
    let devices = devices_in(repo, name, table)?;
    let hold = minutes_in(repo, name, table, "hold_minutes", DEFAULT_HOLD_MINUTES, HOLD_MINUTES)?;
    let wait = minutes_in(repo, name, table, "wait_minutes", DEFAULT_WAIT_MINUTES, WAIT_MINUTES)?;
    Ok(Resource::new(devices, hold, wait))
}
/// Reads `devices` of `[resources.NAME]`: a list of one to [`MAX_DEVICES`] absolute device paths, each checked.
fn devices_in(repo: &RepoName, name: &str, table: &Table) -> Result<Vec<DevicePath>, ConfigError> {
    let shape = || {
        rules_parse(
            repo,
            format!("`devices` of `[resources.{name}]` must be 1 to {MAX_DEVICES} paths"),
        )
    };
    let paths = table.get("devices").and_then(Value::as_array).ok_or_else(shape)?;
    if paths.is_empty() || paths.len() > MAX_DEVICES {
        return Err(shape());
    }
    paths
        .iter()
        .map(|path| {
            let text = path.as_str().ok_or_else(shape)?;
            DevicePath::try_from(text)
                .map_err(|error| rules_parse(repo, format!("`devices` of `[resources.{name}]`: {error}")))
        })
        .collect()
}
/// Reads a whole number of minutes of `[resources.NAME]` from `table`, or `default` when the key is absent.
fn minutes_in(
    repo: &RepoName,
    name: &str,
    table: &Table,
    key: &str,
    default: u64,
    bounds: RangeInclusive<u64>,
) -> Result<Duration, ConfigError> {
    let count = match table.get(key) {
        None => default,
        Some(value) => value
            .as_integer()
            .and_then(|count| u64::try_from(count).ok())
            .filter(|count| bounds.contains(count))
            .ok_or_else(|| {
                rules_parse(
                    repo,
                    format!(
                        "`{key}` of `[resources.{name}]` must be a whole number of minutes from {} to {}",
                        bounds.start(),
                        bounds.end()
                    ),
                )
            })?,
    };
    Ok(Duration::from_secs(count.saturating_mul(60)))
}
/// Checks every top-level section and key of a rules file against [`SECTION_RULES`] and [`MACHINE_WIDE`].
fn validate_sections(
    repo: &RepoName,
    table: &Table,
    resources: &BTreeMap<CheckName, Resource>,
) -> Result<(), ConfigError> {
    for (name, value) in table {
        let Some((_, project, machine_wide)) = SECTION_RULES.iter().find(|r| r.0 == name) else {
            if listed(MACHINE_WIDE, name) {
                return Err(ConfigError::RulesMachineWide {
                    repo: repo.clone(),
                    key: machine_wide_key(name, value),
                });
            }
            return Err(rules_parse(repo, format!("unknown section or key `{name}`")));
        };
        let Some(section) = value.as_table() else {
            return Err(rules_parse(repo, format!("`{name}` must be a table")));
        };
        for (key, value) in section {
            if listed(machine_wide, key) {
                return Err(ConfigError::RulesMachineWide {
                    repo: repo.clone(),
                    key: format!("[{name}] {key}"),
                });
            }
            if !listed(project, key) {
                return Err(rules_parse(repo, format!("unknown key `[{name}] {key}`")));
            }
            if name == "repo" {
                match key.as_str() {
                    "checks" => validate_known_keys(repo, "repo.checks", value, REPO_CHECKS_KEYS)?,
                    "release" => validate_known_keys(repo, "repo.release", value, REPO_RELEASE_KEYS)?,
                    "prompts" => validate_known_keys(repo, "repo.prompts", value, REPO_PROMPTS_KEYS)?,
                    "stages" => validate_stages(repo, value, resources)?,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Checks that `value` is a table whose keys are all listed in `allowed`, naming `section` in errors.
fn validate_known_keys(repo: &RepoName, section: &str, value: &Value, allowed: &str) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Err(rules_parse(repo, format!("`[{section}]` must be a table")));
    };
    for key in table.keys() {
        if !listed(allowed, key) {
            return Err(rules_parse(repo, format!("unknown key `[{section}] {key}`")));
        }
    }
    Ok(())
}
/// Checks `[repo.stages]`: only the six stage lists, each a list of check tables with only `name`, `kind`, `run`,
/// `checklist`, `timeout_minutes`, `wait`, `on_fail`, `follow_up`, `needs`, `observe_minutes`, `every_minutes` and
/// `token`, and the keys `retry_minutes` and `task_checks`, then validates the checks as [`Stages`] and verifies every
/// `needs` entry is declared in `resources`.
fn validate_stages(
    repo: &RepoName,
    value: &Value,
    resources: &BTreeMap<CheckName, Resource>,
) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Err(rules_parse(repo, "`[repo.stages]` must be a table".to_owned()));
    };
    for (key, entry) in table {
        if !listed(REPO_STAGES_KEYS, key) {
            return Err(rules_parse(repo, format!("unknown key `[repo.stages] {key}`")));
        }
        if !listed(STAGE_LIST_KEYS, key) {
            continue;
        }
        let Some(array) = entry.as_array() else {
            return Err(rules_parse(
                repo,
                format!("`[repo.stages] {key}` must be a list of checks"),
            ));
        };
        for check in array {
            let Some(check_table) = check.as_table() else {
                return Err(rules_parse(
                    repo,
                    format!("a check of `[repo.stages] {key}` must be a table"),
                ));
            };
            for check_key in check_table.keys() {
                if !listed(STAGE_CHECK_KEYS, check_key) {
                    return Err(rules_parse(
                        repo,
                        format!("unknown key `[repo.stages] {key}` check `{check_key}`"),
                    ));
                }
            }
        }
    }
    let stages = value
        .clone()
        .try_into::<Stages>()
        .map_err(|error| rules_parse(repo, format!("[repo.stages]: {}", error.to_string().trim())))?;
    for (stage, checks) in stages.iter() {
        for check in checks {
            for need in check.needs() {
                if !resources.contains_key(need) {
                    return Err(rules_parse(
                        repo,
                        format!(
                            "[repo.stages]: check `{}` of `{}` needs undeclared resource `{}`",
                            check.name().as_str(),
                            stage.as_str(),
                            need.as_str(),
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether a comma-separated key list contains `key`.
fn listed(keys: &str, key: &str) -> bool {
    !keys.is_empty() && keys.split(',').any(|entry| entry == key)
}
/// The key to name when a machine-wide section or key is refused.
fn machine_wide_key(section: &str, value: &Value) -> String {
    match value.as_table().and_then(|table| table.iter().next()) {
        Some((key, _)) => format!("[{section}] {key}"),
        None => format!("[{section}]"),
    }
}
/// Builds a rules parse error whose source names `message`.
fn rules_parse(repo: &RepoName, message: String) -> ConfigError {
    rules_error(repo, toml::de::Error::custom(message))
}
/// Builds a rules parse error for `repo` from a TOML error.
fn rules_error(repo: &RepoName, source: toml::de::Error) -> ConfigError {
    ConfigError::RulesParse {
        repo: repo.clone(),
        source: Box::new(source),
    }
}
/// The `[repos.<repo>]` table of `base`, if it exists.
fn base_repo_table<'a>(base: &'a Table, repo: &RepoName) -> Option<&'a Table> {
    base.get("repos")?.as_table()?.get(repo.as_str())?.as_table()
}
/// Refuses a `[repo]` key that `[repos.<repo>]` of `agents.toml` also sets, recursing into tables.
fn check_twice(repo: &RepoName, base: &Table, rules: &Table, prefix: &str) -> Result<(), ConfigError> {
    for (key, value) in rules {
        let Some(base_value) = base.get(key) else {
            continue;
        };
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let (Value::Table(base_table), Value::Table(rules_table)) = (base_value, value) {
            check_twice(repo, base_table, rules_table, &path)?;
        } else {
            return Err(ConfigError::RulesTwice {
                repo: repo.clone(),
                key: path,
            });
        }
    }
    Ok(())
}

/// Lays `rules` over `base` key by key: tables merge, every other value replaces the base one whole.
fn overlay(base: &mut Table, rules: &Table) {
    for (key, value) in rules {
        if let (Some(Value::Table(mut base_table)), Value::Table(rules_table)) = (base.remove(key), value) {
            overlay(&mut base_table, rules_table);
            base.insert(key.clone(), Value::Table(base_table));
        } else {
            base.insert(key.clone(), value.clone());
        }
    }
}
/// Fills the `[repo]` keys that `section` supplies with valid placeholders, for validating the rest of `agents.toml`.
fn fill_required_repo_keys(table: &mut Table, repo: &RepoName, section: &Table) {
    let Some(repo_table) = repo_table_mut(table, repo) else {
        return;
    };
    for (key, placeholder) in [
        ("gate", Value::Array(vec![Value::String("true".to_owned())])),
        ("base_branch", Value::String("main".to_owned())),
    ] {
        if section.contains_key(key) {
            repo_table.entry(key.to_owned()).or_insert(placeholder);
        }
    }
    let Some(Value::Table(release_section)) = section.get("release") else {
        return;
    };
    // Without a release table in the base, a partial `[repo.release]` must be refused on the rules overlay and
    // attributed to the rules file, not to a placeholder table inserted into `agents.toml`.
    let Some(Value::Table(release)) = repo_table.get_mut("release") else {
        return;
    };
    for (key, placeholder) in [
        ("whatsnew", Value::String("placeholder".to_owned())),
        ("fragment", Value::String("placeholder".to_owned())),
        ("tags", Value::Array(vec![Value::String("placeholder".to_owned())])),
    ] {
        if release_section.contains_key(key) {
            release.entry(key.to_owned()).or_insert(placeholder);
        }
    }
}
/// Lays `section` over `[repos.<repo>]` of `table`.
fn overlay_repo_section(table: &mut Table, repo: &RepoName, section: &Table) -> Result<(), ConfigError> {
    let Some(repo_table) = repo_table_mut(table, repo) else {
        return Err(ConfigError::RulesUnknownRepo { repo: repo.clone() });
    };
    overlay(repo_table, section);
    Ok(())
}
/// The mutable `[repos.<repo>]` table of `table`, if it exists.
fn repo_table_mut<'a>(table: &'a mut Table, repo: &RepoName) -> Option<&'a mut Table> {
    table
        .get_mut("repos")?
        .as_table_mut()?
        .get_mut(repo.as_str())?
        .as_table_mut()
}

#[cfg(test)]
mod tests;
