//! Unit tests for `[supervisors.NAME]` parsing and validation.

use std::collections::BTreeMap;

use super::*;
use crate::config::{
    AccountError, AccountName, CliKind, Config, ConfigError, ContextKey, ModelName, RepoName, SandboxMode,
};
use crate::ids::{NameKind, NameRule};

/// A valid configuration with one agent, one investigator, the owner token required and the full sandbox.
const BASE: &str = r#"
[agents.normal]
cli = "codex"

[investigators.inv]
cli = "claude"

[tiers]
normal = ["normal"]

[control]
require_token = true

[sandbox]
mode = "full"
"#;

#[test]
fn a_supervisor_is_read_with_its_permissions() {
    let text = format!(
        r#"{BASE}
[accounts.comp-claude]
owner = "comp"

[supervisors.alpha]
cli = "claude"
model = "claude-opus-5-5"
args = ["--flag", "value"]
max_context = 100000
context = 200000
output = 32000
capabilities = ["build:rust"]
account = "comp-claude"
sandbox = "full"
permissions = ["answer", "stop", "pause", "unpause", "resume", "renew", "say", "remove", "swap", "add", "accept", "run"]
checks = "test_changes"
"#
    );

    let config = Config::from_toml_str(&text).expect("valid supervisors configuration");
    let supervisors = config.supervisors();
    assert_eq!(supervisors.len(), 1);
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = supervisors.get(&name).expect("alpha supervisor");
    assert_eq!(supervisor.investigator.cli, CliKind::Claude);
    assert_eq!(
        supervisor.investigator.model.as_ref().map(ModelName::as_str),
        Some("claude-opus-5-5")
    );
    assert_eq!(
        supervisor
            .investigator
            .args
            .as_slice()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["--flag", "value"]
    );
    assert_eq!(supervisor.investigator.max_context, Some(100_000));
    assert_eq!(supervisor.investigator.context, Some(200_000));
    assert_eq!(supervisor.investigator.output, Some(32_000));
    assert_eq!(supervisor.investigator.capabilities, vec!["build:rust".to_owned()]);
    let account: AccountName = "comp-claude".parse().expect("account name");
    assert_eq!(supervisor.investigator.account, Some(account));
    assert_eq!(supervisor.investigator.sandbox, Some(SandboxMode::Full));
    assert_eq!(
        supervisor.permissions,
        vec![
            Permission::Answer,
            Permission::Stop,
            Permission::Pause,
            Permission::Unpause,
            Permission::Resume,
            Permission::Renew,
            Permission::Say,
            Permission::Remove,
            Permission::Swap,
            Permission::Add,
            Permission::Accept,
            Permission::Run,
        ]
    );
    assert_eq!(supervisor.checks, ChecksPermission::TestChanges);
}

#[test]
fn a_supervisor_defaults_to_read_only_and_no_checks() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\n");

    let config = Config::from_toml_str(&text).expect("valid supervisor with defaults");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");
    assert_eq!(supervisor.investigator.cli, CliKind::Claude);
    assert_eq!(supervisor.permissions, Vec::new());
    assert_eq!(supervisor.checks, ChecksPermission::None);
}

#[test]
fn an_unknown_permission_is_refused() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"answer\", \"launch\"]\n");

    let error = Config::from_toml_str(&text).expect_err("an unknown permission must be refused");
    let ConfigError::Parse(source) = &error else {
        panic!("expected a parse error, got {error:?}");
    };
    let message = source.to_string();
    assert!(message.contains("permissions"), "{message}");
    assert!(message.contains("launch"), "{message}");
}

#[test]
fn an_unknown_checks_permission_is_refused() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\nchecks = \"all\"\n");

    let error = Config::from_toml_str(&text).expect_err("an unknown checks policy must be refused");
    let ConfigError::Parse(source) = &error else {
        panic!("expected a parse error, got {error:?}");
    };
    let message = source.to_string();
    assert!(message.contains("checks"), "{message}");
    assert!(message.contains("all"), "{message}");
}

#[test]
fn unknown_supervisor_keys_are_refused() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\nunknown_key = true\n");

    let error = Config::from_toml_str(&text).expect_err("an unknown supervisor key must be refused");
    let ConfigError::Parse(source) = &error else {
        panic!("expected a parse error, got {error:?}");
    };
    assert!(source.to_string().contains("unknown_key"), "{source}");
}

#[test]
fn supervisor_names_follow_the_rule() {
    let longest = "a".repeat(40);
    for valid in ["a", "alpha-1", "a-", longest.as_str()] {
        let parsed: SupervisorName = valid.parse().expect("valid supervisor name");
        assert_eq!(parsed.as_str(), valid);
    }
    let too_long = "a".repeat(41);
    let cases = [
        ("", NameRule::Empty),
        (too_long.as_str(), NameRule::TooLong),
        ("1alpha", NameRule::FirstNotLetter),
        ("-alpha", NameRule::FirstNotLetter),
        ("Alpha", NameRule::FirstNotLetter),
        ("a_b", NameRule::ForbiddenChar('_')),
    ];
    for (text, rule) in cases {
        let error = text.parse::<SupervisorName>().expect_err("invalid supervisor name");
        assert_eq!(error.kind, NameKind::Supervisor);
        assert_eq!(error.value, text);
        assert_eq!(error.rule, rule);
    }
}

#[test]
fn a_supervisor_name_is_the_canonical_ids_type() {
    let name: crate::ids::SupervisorName = "alpha".parse().expect("supervisor name");
    let config = Config::from_toml_str(&format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\n"))
        .expect("valid supervisors configuration");
    assert!(config.supervisors().contains_key(&name));
    let decided = crate::decide::control::DecidedBy::Supervisor { name: name.clone() };
    assert_eq!(decided, crate::decide::control::DecidedBy::Supervisor { name });
}

/// Builds a configuration with one agent, one investigator and one supervisor, with the given sections and
/// per-run sandbox overrides.
fn supervisor_config(
    control: &str,
    sandbox: &str,
    agent_sandbox: &str,
    investigator_sandbox: &str,
    supervisor_sandbox: &str,
) -> Result<Config, ConfigError> {
    Config::from_toml_str(&format!(
        r#"
[agents.normal]
cli = "codex"
{agent_sandbox}

[investigators.inv]
cli = "claude"
{investigator_sandbox}

[tiers]
normal = ["normal"]

{control}

{sandbox}

[supervisors.alpha]
cli = "claude"
{supervisor_sandbox}
"#
    ))
}

#[test]
fn supervisors_need_the_token_and_the_full_sandbox() {
    let full = "[sandbox]\nmode = \"full\"";
    let required = "[control]\nrequire_token = true";

    let error = supervisor_config("", full, "", "", "").expect_err("a supervisor needs the token");
    assert!(matches!(error, ConfigError::SupervisorsRequireToken), "{error:?}");

    let error =
        supervisor_config("[control]\nrequire_token = false", full, "", "", "").expect_err("token must be required");
    assert!(matches!(error, ConfigError::SupervisorsRequireToken), "{error:?}");

    let cases = [
        (required, "", "", "", "", "[sandbox] mode", SandboxMode::Off),
        (
            required,
            "[sandbox]\nmode = \"writes\"",
            "",
            "",
            "",
            "[sandbox] mode",
            SandboxMode::Writes,
        ),
        (
            required,
            full,
            "sandbox = \"writes\"",
            "",
            "",
            "agents.normal.sandbox",
            SandboxMode::Writes,
        ),
        (
            required,
            full,
            "",
            "sandbox = \"off\"",
            "",
            "investigators.inv.sandbox",
            SandboxMode::Off,
        ),
        (
            required,
            full,
            "",
            "",
            "sandbox = \"off\"",
            "supervisors.alpha.sandbox",
            SandboxMode::Off,
        ),
    ];
    for (control, sandbox, agent, investigator, supervisor, key, mode) in cases {
        let error = supervisor_config(control, sandbox, agent, investigator, supervisor)
            .expect_err("a weaker sandbox must be refused");
        match error {
            ConfigError::SupervisorsRequireFullSandbox {
                key: actual_key,
                mode: actual_mode,
            } => {
                assert_eq!(actual_key, key);
                assert_eq!(actual_mode, mode);
            }
            other => panic!("expected a full-sandbox error, got {other:?}"),
        }
    }

    supervisor_config(required, full, "", "", "").expect("token and full sandbox are valid");
}

#[test]
fn a_supervisor_may_not_share_a_name_with_an_agent() {
    let text = format!("{BASE}\n[supervisors.normal]\ncli = \"claude\"\n");
    let error = Config::from_toml_str(&text).expect_err("a supervisor may not be an agent");
    assert!(
        matches!(error, ConfigError::SupervisorNameIsAgent { ref name } if name.as_str() == "normal"),
        "{error:?}"
    );

    let text = format!("{BASE}\n[supervisors.inv]\ncli = \"claude\"\n");
    let error = Config::from_toml_str(&text).expect_err("a supervisor may not be an investigator");
    assert!(
        matches!(error, ConfigError::SupervisorNameIsInvestigator { ref name } if name.as_str() == "inv"),
        "{error:?}"
    );
}

#[test]
fn a_supervisor_account_must_exist() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\naccount = \"comp-missing\"\n");

    let error = Config::from_toml_str(&text).expect_err("an unknown account must be refused");
    assert!(
        matches!(
            error,
            ConfigError::Account(AccountError::UnknownAccount {
                key: ContextKey::Supervisor,
                ref name,
                ref account,
            }) if name == "alpha" && account.as_str() == "comp-missing"
        ),
        "{error:?}"
    );
}

#[test]
fn a_rules_file_may_not_set_supervisors() {
    let base = format!("{BASE}\n[repos.demo]\nbase_branch = \"main\"\ngate = [\"make\"]\n");
    let repo: RepoName = "demo".parse().expect("repository name");
    let mut rules = BTreeMap::new();
    rules.insert(repo.clone(), "[supervisors.alpha]\ncli = \"claude\"\n".to_owned());

    let error = Config::for_repos(&base, &rules).expect_err("a rules file may not set supervisors");
    assert!(
        matches!(&error, ConfigError::RulesMachineWide { repo: refused_repo, key } if *refused_repo == repo && key.contains("supervisors")),
        "{error:?}"
    );
}

#[test]
fn a_configuration_without_supervisors_reads_as_before() {
    let config = Config::from_toml_str(BASE).expect("valid configuration without supervisors");
    assert!(config.supervisors().is_empty());
    assert!(config.control().require_token());
    assert_eq!(config.sandbox().mode(), SandboxMode::Full);
    assert_eq!(config.agents().len(), 1);
    assert_eq!(config.investigators().len(), 1);

    let legacy = "[agents.normal]\ncli = \"codex\"\n[tiers]\nnormal = [\"normal\"]\n";
    let config = Config::from_toml_str(legacy).expect("legacy configuration without supervisors still loads");
    assert!(config.supervisors().is_empty());
    assert!(!config.control().require_token());
    assert_eq!(config.sandbox().mode(), SandboxMode::Off);
}

#[test]
fn an_unused_account_keeps_its_old_message_without_supervisors() {
    let text = "[accounts.comp-claude]\nowner = \"comp\"\n";
    let error = Config::from_toml_str(text).expect_err("an unused account should be refused");

    if let ConfigError::Account(AccountError::Unused { ref account }) = error {
        assert_eq!(account.as_str(), "comp-claude");
    } else {
        panic!("expected ConfigError::Account(AccountError::Unused {{ account }}), got {error:?}");
    }

    assert_eq!(
        error.to_string(),
        "account comp-claude is used by no agent or investigator: name it with `account = \"comp-claude\"` or remove it"
    );
}

#[test]
fn a_supervisor_context_of_zero_is_refused() {
    let text = format!(
        r#"{BASE}
[supervisors.alpha]
cli = "claude"
context = 0
"#
    );

    let error = Config::from_toml_str(&text).expect_err("context of zero must be refused");
    let ConfigError::AgentContextZero { key, name, .. } = &error else {
        panic!("expected AgentContextZero, got {error:?}");
    };
    assert_eq!(*key, ContextKey::Supervisor);
    assert_eq!(name, "alpha");
}

#[test]
fn a_supervisor_output_of_zero_is_refused() {
    let text = format!(
        r#"{BASE}
[supervisors.alpha]
cli = "claude"
context = 1000
output = 0
"#
    );

    let error = Config::from_toml_str(&text).expect_err("output of zero must be refused");
    let ConfigError::AgentOutputZero { key, name, .. } = &error else {
        panic!("expected AgentOutputZero, got {error:?}");
    };
    assert_eq!(*key, ContextKey::Supervisor);
    assert_eq!(name, "alpha");
}

#[test]
fn a_supervisor_output_above_context_is_refused() {
    let text = format!(
        r#"{BASE}
[supervisors.alpha]
cli = "claude"
context = 1000
output = 1001
"#
    );

    let error = Config::from_toml_str(&text).expect_err("output above context must be refused");
    let ConfigError::AgentOutputAboveContext {
        key,
        name,
        output,
        context,
        ..
    } = &error
    else {
        panic!("expected AgentOutputAboveContext, got {error:?}");
    };
    assert_eq!(*key, ContextKey::Supervisor);
    assert_eq!(name, "alpha");
    assert_eq!(*output, 1001);
    assert_eq!(*context, 1000);
}

#[test]
fn a_supervisor_invalid_capability_is_refused() {
    let text = format!(
        r#"{BASE}
[supervisors.alpha]
cli = "claude"
capabilities = ["gpu:rtx4090"]
"#
    );

    let error = Config::from_toml_str(&text).expect_err("an invalid capability must be refused");
    let ConfigError::InvalidCapability {
        key, name, capability, ..
    } = &error
    else {
        panic!("expected InvalidCapability, got {error:?}");
    };
    assert_eq!(*key, ContextKey::Supervisor);
    assert_eq!(name, "alpha");
    assert_eq!(capability, "gpu:rtx4090");
}

#[test]
fn permissions_round_trip_through_their_names() {
    let cases = [
        (Permission::Answer, "answer"),
        (Permission::Stop, "stop"),
        (Permission::Pause, "pause"),
        (Permission::Unpause, "unpause"),
        (Permission::Resume, "resume"),
        (Permission::Renew, "renew"),
        (Permission::Say, "say"),
        (Permission::Remove, "remove"),
        (Permission::Swap, "swap"),
        (Permission::Add, "add"),
        (Permission::Accept, "accept"),
        (Permission::Notify, "notify"),
        (Permission::Run, "run"),
    ];

    for (permission, name) in cases {
        assert_eq!(permission.as_str(), name);
        let parsed: Permission = name.parse().expect("valid permission name");
        assert_eq!(parsed, permission);
    }
}

#[test]
fn notify_permission_round_trips_through_its_name() {
    let parsed: Permission = "notify".parse().expect("valid permission name");
    assert_eq!(parsed, Permission::Notify);
    assert_eq!(parsed.as_str(), "notify");
}

#[test]
fn checks_permissions_round_trip_through_their_names() {
    let cases = [
        (ChecksPermission::None, "none"),
        (ChecksPermission::TestChanges, "test_changes"),
    ];

    for (permission, name) in cases {
        assert_eq!(permission.to_string(), name);
        let parsed: ChecksPermission = name.parse().expect("valid checks permission name");
        assert_eq!(parsed, permission);
    }
}

#[test]
fn unknown_permission_message_lists_every_permission_name() {
    let result: Result<Permission, InvalidPermission> = "launch".parse();
    assert!(result.is_err());

    let error = result.unwrap_err();
    assert_eq!(error.value, "launch");
    assert_eq!(
        error.to_string(),
        "unknown permission \"launch\" in `permissions`: expected one of answer, stop, pause, unpause, resume, renew, say, remove, swap, add, accept, notify, run"
    );
}

#[test]
fn every_permission_variant_is_listed_in_all() {
    // Exhaustive match: a new Permission variant makes this fail to compile until it is handled here,
    // and then fails below unless it is also listed in Permission::ALL.
    let mut listed = [false; Permission::ALL.len()];
    for permission in Permission::ALL {
        let index = match permission {
            Permission::Answer => 0,
            Permission::Stop => 1,
            Permission::Pause => 2,
            Permission::Unpause => 3,
            Permission::Resume => 4,
            Permission::Renew => 5,
            Permission::Say => 6,
            Permission::Remove => 7,
            Permission::Swap => 8,
            Permission::Add => 9,
            Permission::Accept => 10,
            Permission::Notify => 11,
            Permission::Run => 12,
        };
        assert!(!listed[index], "duplicate permission {permission:?} in Permission::ALL");
        listed[index] = true;
    }
    assert!(
        listed.into_iter().all(|seen| seen),
        "a permission variant is missing from Permission::ALL"
    );
}

#[test]
fn a_supervisor_reads_its_wake_limits_with_their_defaults() {
    let text = format!(
        r#"{BASE}
[supervisors.alpha]
cli = "claude"
"#
    );

    let config = Config::from_toml_str(&text).expect("valid supervisors configuration");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");
    assert_eq!(supervisor.stall_minutes.whole_minutes(), 30);
    assert_eq!(supervisor.runs_per_hour.get(), 6);
    assert_eq!(supervisor.run_minutes.whole_minutes(), 20);
}

#[test]
fn a_supervisor_wake_limit_of_zero_is_refused() {
    for key in ["stall_minutes", "runs_per_hour", "run_minutes"] {
        let text = format!(
            r#"{BASE}
[supervisors.alpha]
cli = "claude"
{key} = 0
"#
        );

        let error = Config::from_toml_str(&text).expect_err("a wake limit of zero must be refused");
        let ConfigError::Parse(parse) = &error else {
            panic!("{key}: a zero wake limit is a parse error, got {error:?}");
        };
        let span = parse.span().expect("the refused value has a position in the file");
        assert_eq!(
            text.get(span.clone()),
            Some("0"),
            "{key}: the position is the refused value"
        );
        assert!(
            text.get(..span.start)
                .is_some_and(|before| before.ends_with(&format!("{key} = "))),
            "{key}: the refused value is the value of {key}"
        );
    }
}

#[test]
fn a_supervisor_converts_its_wake_limits_for_the_loop() {
    let text = format!(
        r#"{BASE}
[supervisors.alpha]
cli = "claude"
runs_per_hour = 4
run_minutes = 15
stall_minutes = 45
"#
    );

    let config = Config::from_toml_str(&text).expect("valid supervisors configuration");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");
    let limits = supervisor.wake_limits();
    assert_eq!(limits.runs_per_hour, std::num::NonZeroU32::new(4).expect("four"));
    assert_eq!(limits.run_length, std::time::Duration::from_mins(15));
    assert_eq!(supervisor.stall_after(), std::time::Duration::from_mins(45));
}

#[test]
fn a_supervisor_lists_its_documents_from_the_shared_directory() {
    let text = format!(
        "{BASE}\n[supervisors.alpha]\ncli = \"claude\"\ndocuments = [\"alpha-duties.md\", \"docs/notes.md\"]\n"
    );

    let config = Config::from_toml_str(&text).expect("valid supervisor documents");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");

    assert_eq!(
        supervisor
            .documents
            .iter()
            .map(crate::repo_path::RepoPath::as_str)
            .collect::<Vec<_>>(),
        ["alpha-duties.md", "docs/notes.md"]
    );
}

#[test]
fn a_supervisor_documents_default_to_empty() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\n");

    let config = Config::from_toml_str(&text).expect("valid supervisor configuration");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");

    assert_eq!(supervisor.documents, Vec::new());
}

#[test]
fn a_supervisor_document_must_stay_in_the_documents_directory() {
    for bad in ["../secret.md", "/etc/passwd", "a/../b.md", "./notes.md"] {
        let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\ndocuments = [{bad:?}]\n");

        let error = Config::from_toml_str(&text).expect_err("a document outside the directory must be refused");

        let ConfigError::Parse(parse) = &error else {
            panic!("{bad}: expected a parse error, got {error:?}");
        };
        assert!(parse.message().contains(bad), "{bad}: {error}");
    }
}

#[test]
fn a_supervisor_is_given_the_revive_permission() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"revive\", \"answer\"]\n");

    let config = Config::from_toml_str(&text).expect("revive is a supervisor permission");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");
    assert_eq!(supervisor.revive, Revive::Allowed);
    assert_eq!(supervisor.permissions, vec![Permission::Answer]);
}

#[test]
fn a_supervisor_without_revive_has_no_revive_permission() {
    let text = format!("{BASE}\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"answer\"]\n");

    let config = Config::from_toml_str(&text).expect("valid supervisors configuration");
    let name: SupervisorName = "alpha".parse().expect("supervisor name");
    let supervisor = config.supervisors().get(&name).expect("alpha supervisor");
    assert_eq!(supervisor.revive, Revive::Denied);
}
