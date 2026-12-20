//! The rules of a project in `AGENTS_HOME/rules/<repo>.toml`, laid over `agents.toml`.
//!
//! A rules file holds the project keys of the table in the brief and a `[repo]` table with the keys of
//! `[repos.<repo>]`. The effective configuration of a repository is `agents.toml` with that file laid over it key by
//! key; the global configuration gets every rules file's `[repo]` over its `[repos.<repo>]` entry.

use std::collections::BTreeMap;

use toml::{Table, Value};

use super::{Config, ConfigError, MAX_CONFIG_BYTES, RawConfig, RepoName};

/// Which keys of a section of `agents.toml` a rules file may set.
#[derive(Debug, Clone, Copy)]
enum SectionKeys {
    /// No key of the section may appear in a rules file.
    MachineWide,
    /// Only the listed project keys may appear; the listed machine-wide keys are refused as machine-wide.
    Split {
        /// Keys that may appear in a rules file.
        project: &'static [&'static str],
        /// Keys of the section that stay machine-wide.
        machine_wide: &'static [&'static str],
    },
}

/// How one top-level section of `agents.toml` is split between a rules file and `agents.toml`.
#[derive(Debug, Clone, Copy)]
struct SectionRule {
    /// The top-level section or key name.
    name: &'static str,
    /// Which keys of the section a rules file may set.
    keys: SectionKeys,
}

/// The single table of sections and keys a rules file may set; everything else stays machine-wide or is unknown.
const SECTION_RULES: &[SectionRule] = &[
    project(
        "repo",
        &[
            "release",
            "base_branch",
            "gate",
            "gate_timeout_minutes",
            "checks",
            "publication",
        ],
        &[],
    ),
    project(
        "limits",
        &[
            "round_minutes",
            "lead_shift_minutes",
            "idle_team_minutes",
            "idle_team_restarts",
            "idle_run_minutes",
            "max_turns",
            "turn_limit_resumes",
            "wake_ups_per_message",
            "share_answer_minutes",
        ],
        &[
            "quota_pause_minutes",
            "rate_limit_pause_minutes",
            "tail_lines",
            "runs_per_agent",
            "runs_per_worker",
            "run_memory_max_mib",
            "run_cpu_percent",
            "run_tasks_max",
        ],
    ),
    project(
        "workers",
        &[
            "tries",
            "seconds",
            "wait_seconds",
            "steps_per_task",
            "step_wait_minutes",
            "gate_triage",
            "checklist_minutes",
        ],
        &["judge_last", "poor_percent"],
    ),
    project(
        "replacement",
        &["new_sessions", "mode", "replacements", "rejections", "busy_after"],
        &["agents", "limit_retries", "limit_wait_minutes"],
    ),
    project("security", &["check", "paths", "document"], &["agents"]),
    project(
        "review",
        &[
            "allow_second_opinion_on_blocker",
            "min_first_full_reviews",
            "fix_passes",
            "check_passes",
            "replace_after_minutes",
        ],
        &[],
    ),
    project("merge", &["conflict_passes", "investigator_pass"], &[]),
    project("publish", &["tries"], &[]),
    project("plan", &["roles", "bounces", "check_seconds", "check_refuse"], &[]),
    project("split", &["part_limit", "corrections", "unit"], &[]),
    project("findings", &["keep_days", "max_shown", "max_chars"], &[]),
    project(
        "commit_reminder",
        &["lines", "minutes", "cut_after", "context_percent"],
        &[],
    ),
    project("serena", &["remind_after"], &[]),
    project("session", &["max_context"], &[]),
    project("restart", &["session"], &[]),
    project("investigations", &["answer_minutes"], &[]),
    machine_wide("language"),
    machine_wide("agents"),
    machine_wide("investigators"),
    machine_wide("accounts"),
    machine_wide("tiers"),
    machine_wide("binaries"),
    machine_wide("build"),
    machine_wide("watchdog"),
    machine_wide("disk"),
    machine_wide("snapshot"),
    machine_wide("git"),
    machine_wide("github"),
    machine_wide("notifications"),
    machine_wide("questions"),
    machine_wide("history"),
    machine_wide("log"),
    machine_wide("web"),
    machine_wide("sandbox"),
    machine_wide("verify"),
    machine_wide("control"),
    machine_wide("repos"),
];

/// A section rule whose listed project keys are allowed and whose listed machine-wide keys are refused as such.
const fn project(
    name: &'static str,
    project: &'static [&'static str],
    machine_wide: &'static [&'static str],
) -> SectionRule {
    SectionRule {
        name,
        keys: SectionKeys::Split { project, machine_wide },
    }
}

/// A section rule for a section that stays machine-wide as a whole.
const fn machine_wide(name: &'static str) -> SectionRule {
    SectionRule {
        name,
        keys: SectionKeys::MachineWide,
    }
}

/// Keys of `[repo.checks]` a rules file may set: every key of `[repos.<repo>.checks]`.
const REPO_CHECKS_KEYS: &[&str] = &[
    "test_paths",
    "code_paths",
    "protected_paths",
    "commit_guard",
    "versioned_dirs",
    "worker_paths",
    "worker_checklist",
];

/// Keys of `[repo.release]` a rules file may set: every key of `[repos.<repo>.release]`.
const REPO_RELEASE_KEYS: &[&str] = &["whatsnew", "fragment", "tags"];

/// A validated rules file: the project sections and the `[repo]` table separated from each other.
#[derive(Debug)]
struct ValidatedRules {
    /// The project sections laid over the root of `agents.toml`.
    project: Table,
    /// The `[repo]` table laid over `[repos.<repo>]`.
    repo: Option<Table>,
}

/// The global configuration and one effective configuration for every repository with a rules file.
#[derive(Debug, Clone)]
pub struct RepoConfigs {
    /// The global configuration, with every rules file's `[repo]` laid over its `[repos.<repo>]`.
    global: Config,
    /// The effective configuration of each repository that has a rules file.
    effective: BTreeMap<RepoName, Config>,
}

impl RepoConfigs {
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
}

/// Parses `text` and lays the rules of `rules` over it.
///
/// # Errors
/// The errors of [`Config::from_toml_str`] and [`ConfigError::RulesMachineWide`], [`ConfigError::RulesTwice`],
/// [`ConfigError::RulesUnknownRepo`] and [`ConfigError::RulesParse`].
pub(super) fn for_repos(text: &str, rules: &BTreeMap<RepoName, String>) -> Result<RepoConfigs, ConfigError> {
    if rules.is_empty() {
        return Ok(RepoConfigs {
            global: Config::from_toml_str(text)?,
            effective: BTreeMap::new(),
        });
    }
    if text.len() > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge {
            len: text.len(),
            max: MAX_CONFIG_BYTES,
        });
    }
    let base_table: Table = text.parse().map_err(ConfigError::Parse)?;
    let parsed = parse_rules(&base_table, rules)?;
    validate_base(&base_table, &parsed)?;
    let global_table = global_table(&base_table, &parsed)?;
    let global = parse_table(global_table.clone())?;
    let effective = effective_configs(&global_table, &parsed)?;
    Ok(RepoConfigs { global, effective })
}

/// Parses and validates every rules file, refusing unknown repositories and `[repo]` keys set twice.
fn parse_rules(
    base_table: &Table,
    rules: &BTreeMap<RepoName, String>,
) -> Result<Vec<(RepoName, ValidatedRules)>, ConfigError> {
    let mut parsed = Vec::with_capacity(rules.len());
    for (repo, text) in rules {
        let Some(base_repo) = base_repo_table(base_table, repo) else {
            return Err(ConfigError::RulesUnknownRepo { repo: repo.clone() });
        };
        let validated = validate_rules(repo, text)?;
        if let Some(section) = &validated.repo {
            check_twice(repo, base_repo, section, "")?;
        }
        parsed.push((repo.clone(), validated));
    }
    Ok(parsed)
}

/// Validates `agents.toml` with dummy values for the keys the rules files supply, so base errors are not blamed on
/// a rules file.
fn validate_base(base_table: &Table, parsed: &[(RepoName, ValidatedRules)]) -> Result<(), ConfigError> {
    let mut filled = base_table.clone();
    for (repo, validated) in parsed {
        if let Some(section) = &validated.repo {
            fill_required_repo_keys(&mut filled, repo, section);
        }
    }
    parse_table(filled)?;
    for (repo, validated) in parsed {
        if let Some(section) = &validated.repo {
            let mut temp = base_table.clone();
            overlay_repo_section(&mut temp, repo, section)?;
            match parse_table(temp) {
                Ok(_) => {}
                Err(ConfigError::Parse(source)) => {
                    return Err(ConfigError::RulesParse {
                        repo: repo.clone(),
                        source: Box::new(source),
                    });
                }
                Err(other) => return Err(other),
            }
        }
    }
    Ok(())
}

/// Builds the table of the global configuration: `agents.toml` with every rules file's `[repo]` overlaid.
fn global_table(base_table: &Table, parsed: &[(RepoName, ValidatedRules)]) -> Result<Table, ConfigError> {
    let mut table = base_table.clone();
    for (repo, validated) in parsed {
        if let Some(section) = &validated.repo {
            overlay_repo_section(&mut table, repo, section)?;
        }
    }
    Ok(table)
}

/// Builds one effective configuration per repository: the global table with that repository's project sections over
/// it.
fn effective_configs(
    global_table: &Table,
    parsed: &[(RepoName, ValidatedRules)],
) -> Result<BTreeMap<RepoName, Config>, ConfigError> {
    let mut effective = BTreeMap::new();
    for (repo, validated) in parsed {
        let mut table = global_table.clone();
        overlay(&mut table, &validated.project);
        let config = parse_rules_table(repo, table)?;
        effective.insert(repo.clone(), config);
    }
    Ok(effective)
}

/// Parses and validates `table` with the existing configuration parser.
fn parse_table(table: Table) -> Result<Config, ConfigError> {
    table.try_into::<RawConfig>().map_err(ConfigError::Parse)?.validate()
}

/// Parses `table` for `repo`, attributing a configuration parse error to that rules file.
fn parse_rules_table(repo: &RepoName, table: Table) -> Result<Config, ConfigError> {
    match table.try_into::<RawConfig>() {
        Ok(raw) => raw.validate().map_err(|error| match error {
            ConfigError::Parse(source) => ConfigError::RulesParse {
                repo: repo.clone(),
                source: Box::new(source),
            },
            other => other,
        }),
        Err(source) => Err(ConfigError::RulesParse {
            repo: repo.clone(),
            source: Box::new(source),
        }),
    }
}

/// Parses and validates one rules file of `repo`.
fn validate_rules(repo: &RepoName, text: &str) -> Result<ValidatedRules, ConfigError> {
    if text.len() > MAX_CONFIG_BYTES {
        return Err(rules_parse(
            repo,
            format!(
                "the rules file is {} bytes: the limit is {MAX_CONFIG_BYTES}",
                text.len()
            ),
        ));
    }
    let mut table: Table = text.parse().map_err(|source| ConfigError::RulesParse {
        repo: repo.clone(),
        source: Box::new(source),
    })?;
    validate_sections(repo, &table)?;
    let repo_section = match table.remove("repo") {
        Some(Value::Table(section)) => Some(section),
        Some(_) => return Err(rules_parse(repo, "`[repo]` must be a table".to_owned())),
        None => None,
    };
    Ok(ValidatedRules {
        project: table,
        repo: repo_section,
    })
}

/// Checks every top-level section and key of a rules file against [`SECTION_RULES`].
fn validate_sections(repo: &RepoName, table: &Table) -> Result<(), ConfigError> {
    for (name, value) in table {
        let Some(rule) = SECTION_RULES.iter().find(|rule| rule.name == name) else {
            return Err(rules_parse(repo, format!("unknown section or key `{name}`")));
        };
        match rule.keys {
            SectionKeys::MachineWide => {
                return Err(ConfigError::RulesMachineWide {
                    repo: repo.clone(),
                    key: machine_wide_key(name, value),
                });
            }
            SectionKeys::Split { project, machine_wide } => {
                validate_project_section(repo, name, value, project, machine_wide)?;
            }
        }
    }
    Ok(())
}

/// Checks the keys of one project section of a rules file.
fn validate_project_section(
    repo: &RepoName,
    name: &str,
    value: &Value,
    project: &[&str],
    machine_wide: &[&str],
) -> Result<(), ConfigError> {
    let Some(section) = value.as_table() else {
        return Err(rules_parse(repo, format!("`{name}` must be a table")));
    };
    for (key, value) in section {
        if machine_wide.contains(&key.as_str()) {
            return Err(ConfigError::RulesMachineWide {
                repo: repo.clone(),
                key: format!("[{name}] {key}"),
            });
        }
        if !project.contains(&key.as_str()) {
            return Err(rules_parse(repo, format!("unknown key `[{name}] {key}`")));
        }
        if name == "repo" {
            validate_repo_nested(repo, key, value)?;
        }
    }
    Ok(())
}

/// Checks the keys of `[repo.checks]` and `[repo.release]` against their raw structs.
fn validate_repo_nested(repo: &RepoName, key: &str, value: &Value) -> Result<(), ConfigError> {
    match key {
        "checks" => validate_known_keys(repo, "repo.checks", value, REPO_CHECKS_KEYS),
        "release" => validate_known_keys(repo, "repo.release", value, REPO_RELEASE_KEYS),
        _ => Ok(()),
    }
}

/// Checks that `value` is a table whose keys are all in `allowed`, naming `section` in errors.
fn validate_known_keys(repo: &RepoName, section: &str, value: &Value, allowed: &[&str]) -> Result<(), ConfigError> {
    let Some(table) = value.as_table() else {
        return Err(rules_parse(repo, format!("`[{section}]` must be a table")));
    };
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(rules_parse(repo, format!("unknown key `[{section}] {key}`")));
        }
    }
    Ok(())
}

/// The key to name when a machine-wide section or key is refused.
fn machine_wide_key(section: &str, value: &Value) -> String {
    let Some(table) = value.as_table() else {
        return section.to_owned();
    };
    let Some((key, value)) = table.iter().next() else {
        return format!("[{section}]");
    };
    if value.is_table() {
        format!("[{section}.{key}]")
    } else {
        format!("[{section}] {key}")
    }
}

/// Builds a rules parse error whose source names `message`.
fn rules_parse(repo: &RepoName, message: String) -> ConfigError {
    let source = <toml::de::Error as serde::de::Error>::custom(message);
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
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match (base.get(key), value) {
            (Some(Value::Table(base_table)), Value::Table(rules_table)) => {
                check_twice(repo, base_table, rules_table, &path)?;
            }
            (Some(_), _) => {
                return Err(ConfigError::RulesTwice {
                    repo: repo.clone(),
                    key: path,
                });
            }
            (None, _) => {}
        }
    }
    Ok(())
}

/// Lays `rules` over `base` key by key: tables merge, every other value replaces the base one whole.
fn overlay(base: &mut Table, rules: &Table) {
    for (key, value) in rules {
        match (base.remove(key), value) {
            (Some(Value::Table(mut base_table)), Value::Table(rules_table)) => {
                overlay(&mut base_table, rules_table);
                base.insert(key.clone(), Value::Table(base_table));
            }
            (_, value) => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Fills the `[repo]` keys that `section` supplies with valid placeholders, for validating the rest of `agents.toml`.
fn fill_required_repo_keys(table: &mut Table, repo: &RepoName, section: &Table) {
    let Some(repo_table) = repo_table_mut(table, repo) else {
        return;
    };
    if section.contains_key("gate") && !repo_table.contains_key("gate") {
        repo_table.insert("gate".to_owned(), Value::Array(vec![Value::String("true".to_owned())]));
    }
    if section.contains_key("base_branch") && !repo_table.contains_key("base_branch") {
        repo_table.insert("base_branch".to_owned(), Value::String("main".to_owned()));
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
