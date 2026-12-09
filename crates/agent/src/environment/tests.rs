use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

use agent_core::config::ValueRule;

use super::*;

#[test]
fn an_absolute_path_is_the_home() {
    let environment = Environment::new(Some(OsString::from("/srv/agents-home")));

    let home = environment.home().unwrap();

    assert_eq!(home.root(), Path::new("/srv/agents-home"));
}

#[test]
fn an_unset_variable_says_what_to_set() {
    let error = Environment::new(None).home().unwrap_err();

    assert!(matches!(error, EnvironmentError::NoHome), "{error:?}");
    assert!(error.to_string().contains("AGENTS_HOME"), "{error}");
}

#[test]
fn a_relative_path_is_refused() {
    for value in ["agents", "./agents", "~/agents", ""] {
        let error = Environment::new(Some(OsString::from(value))).home().unwrap_err();

        assert!(
            matches!(&error, EnvironmentError::NotAbsolute { value: v, .. } if v == value),
            "{value}: {error:?}"
        );
    }
}

#[test]
fn a_path_with_a_nul_is_refused() {
    let error = Environment::new(Some(OsString::from("/srv/a\0b"))).home().unwrap_err();

    assert!(
        matches!(&error, EnvironmentError::NotAbsolute { source, .. } if source.rule == ValueRule::ForbiddenChar('\0')),
        "{error:?}"
    );
}

#[test]
fn a_path_that_is_not_text_is_refused() {
    let value = OsString::from_vec(vec![b'/', 0xff, 0xfe]);

    let error = Environment::new(Some(value.clone())).home().unwrap_err();

    assert!(
        matches!(&error, EnvironmentError::NotText { value: v } if *v == value),
        "{error:?}"
    );
}

#[test]
fn an_environment_made_by_hand_is_in_utc_and_has_no_complaint() {
    let environment = Environment::new(None);

    assert_eq!(environment.local_offset(), time::UtcOffset::UTC);
    assert!(environment.offset_error().is_none());
}

// Rule: the daemon tells a run of a team that publishes every item from its own branch its mode through
// AGENT_PUBLICATION, read once, here, at the start of the command: only the value the daemon sets names `per-item`,
// while an absent variable, one that is not text and a value this version does not know all name an integration run,
// whose commits keep the judging they have today. The name is the one the run environment writes.
#[test]
fn the_publication_of_a_run_is_read_out_of_the_process_environment() {
    assert_eq!(publication_of(Some("per-item")), PublicationMode::PerItem);
    assert_eq!(publication_of(Some("integration")), PublicationMode::Integration);
    assert_eq!(publication_of(Some("per_item")), PublicationMode::Integration);
    assert_eq!(publication_of(None), PublicationMode::Integration);
    assert_eq!(
        PublicationMode::ENVIRONMENT_VARIABLE,
        "AGENT_PUBLICATION",
        "the run environment writes this name and this command reads it"
    );
}

#[test]
fn prompts_dir_defaults_to_home_prompts_when_unset() {
    let environment = Environment::new(Some(OsString::from("/srv/agents-home")));
    let home = environment.home().unwrap();

    let resolved = environment.prompts_dir(&home, None).unwrap();

    assert_eq!(resolved, Path::new("/srv/agents-home/prompts"));
}

#[test]
fn prompts_dir_uses_agents_prompts_dir_when_set_to_absolute_path() {
    let environment =
        Environment::new(Some(OsString::from("/srv/agents-home"))).with_prompts_dir("/usr/local/share/prompts");
    let home = environment.home().unwrap();

    let resolved = environment.prompts_dir(&home, None).unwrap();

    assert_eq!(resolved, Path::new("/usr/local/share/prompts"));
}

#[test]
fn prompts_dir_prefers_cli_override_over_agents_prompts_dir() {
    let environment = Environment::new(Some(OsString::from("/srv/agents-home"))).with_prompts_dir("/srv/from-env");
    let home = environment.home().unwrap();

    let resolved = environment
        .prompts_dir(&home, Some(Path::new("/srv/from-cli")))
        .unwrap();

    assert_eq!(resolved, Path::new("/srv/from-cli"));
}

#[test]
fn prompts_dir_treats_empty_agents_prompts_dir_as_unset() {
    let environment = Environment::new(Some(OsString::from("/srv/agents-home"))).with_prompts_dir("");
    let home = environment.home().unwrap();

    let resolved = environment.prompts_dir(&home, None).unwrap();

    assert_eq!(resolved, Path::new("/srv/agents-home/prompts"));
}

#[test]
fn prompts_dir_refuses_relative_agents_prompts_dir() {
    for value in ["prompts", "./prompts", "~/prompts"] {
        let environment = Environment::new(Some(OsString::from("/srv/agents-home"))).with_prompts_dir(value);
        let home = environment.home().unwrap();

        let error = environment.prompts_dir(&home, None).unwrap_err();

        assert!(
            matches!(&error, EnvironmentError::PromptsDirNotAbsolute { value: v, .. } if v == value),
            "{value}: {error:?}"
        );
        assert!(error.to_string().contains("AGENTS_PROMPTS_DIR"), "{error}");
    }
}

#[test]
fn prompts_dir_refuses_non_utf8_agents_prompts_dir() {
    let value = OsString::from_vec(vec![b'/', 0xff, 0xfe]);
    let environment = Environment::new(Some(OsString::from("/srv/agents-home"))).with_prompts_dir(value.clone());
    let home = environment.home().unwrap();

    let error = environment.prompts_dir(&home, None).unwrap_err();

    assert!(
        matches!(&error, EnvironmentError::PromptsDirNotText { value: v } if *v == value),
        "{error:?}"
    );
    assert!(error.to_string().contains("AGENTS_PROMPTS_DIR"), "{error}");
}

#[test]
fn prompts_dir_resolves_relative_cli_override_against_current_directory() {
    let environment = Environment::new(Some(OsString::from("/srv/agents-home")))
        .in_directory(PathBuf::from("/srv/checkout"))
        .with_prompts_dir("/srv/from-env");
    let home = environment.home().unwrap();

    let resolved = environment.prompts_dir(&home, Some(Path::new("prompts"))).unwrap();

    assert_eq!(resolved, Path::new("/srv/checkout/prompts"));
}

#[test]
fn prompts_dir_reports_no_directory_when_cli_override_is_relative_and_cwd_is_unavailable() {
    let environment = Environment::new(Some(OsString::from("/srv/agents-home")));
    let home = environment.home().unwrap();

    let error = environment.prompts_dir(&home, Some(Path::new("prompts"))).unwrap_err();

    assert!(matches!(error, EnvironmentError::NoDirectory(_)), "{error:?}");
}
