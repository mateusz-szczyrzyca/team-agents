//! Restricted environment regressions for the future hosted bus.

use agent_core::config::{AbsolutePath, InvalidValue, ValueRule};
use std::collections::BTreeMap;
use std::ffi::OsString;

use super::{BusEnvironmentPaths, build_environment};

#[test]
fn hosted_bus_environment_contains_only_trusted_paths_and_startup_language() {
    for language in [None, Some("en_US.UTF-8"), Some("C.UTF-8")] {
        let mut startup: BTreeMap<OsString, OsString> = [
            ("AGENTS_HOME", "/untrusted/agents"),
            ("HOME", "/untrusted/home"),
            ("PATH", "/untrusted/bin:/home/worker/.cargo/bin:/home/worker/go/bin"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/untrusted/bus"),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
            ("GIT_CONFIG_VALUE_0", "/untrusted/monitor"),
            ("GIT_CONFIG_PARAMETERS", "core.fsmonitor=/untrusted/monitor"),
            ("GIT_DIR", "/untrusted/git"),
            ("ANTHROPIC_API_KEY", "fixture-secret"),
            ("OPENAI_API_KEY", "fixture-secret"),
            ("LD_PRELOAD", "/untrusted/library.so"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        if let Some(value) = language {
            startup.insert("LANG".into(), value.into());
        }

        let actual = build_environment(
            BusEnvironmentPaths {
                agents_home: &"/srv/agents".parse::<AbsolutePath>().unwrap(),
                home: &"/home/daemon".parse::<AbsolutePath>().unwrap(),
                binary_dir: &"/opt/team agents/bin".parse::<AbsolutePath>().unwrap(),
            },
            &startup,
        )
        .unwrap();

        let expected = [
            ("AGENTS_HOME", "/srv/agents"),
            ("HOME", "/home/daemon"),
            ("LANG", language.unwrap_or("C")),
            ("PATH", "/opt/team agents/bin:/usr/bin:/bin:/usr/sbin:/sbin"),
            ("AGENT_HOSTED_BUS", "1"),
        ]
        .into_iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn hosted_bus_environment_refuses_a_binary_directory_with_a_path_separator() {
    let result = build_environment(
        BusEnvironmentPaths {
            agents_home: &"/srv/agents".parse::<AbsolutePath>().unwrap(),
            home: &"/home/daemon".parse::<AbsolutePath>().unwrap(),
            binary_dir: &"/opt/team:agents/bin".parse::<AbsolutePath>().unwrap(),
        },
        &BTreeMap::new(),
    );

    assert!(matches!(result, Err(std::env::JoinPathsError { .. })));
}

#[test]
fn environment_path_inputs_refuse_empty_and_relative_directories() {
    for (value, rule) in [("", ValueRule::Empty), ("bin", ValueRule::NotAbsolute)] {
        assert!(matches!(value.parse::<AbsolutePath>(), Err(InvalidValue { rule: actual, .. }) if actual == rule));
    }
}
