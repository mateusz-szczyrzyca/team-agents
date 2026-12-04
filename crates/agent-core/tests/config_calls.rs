//! Bounds and defaults for outside-call history configuration.
use agent_core::config::Config;

#[test]
fn outside_call_defaults_and_bounds() {
    let config = Config::from_toml_str("").unwrap();
    assert_eq!(
        (config.log().call_output_bytes(), config.log().calls_keep_days()),
        (4096, 14)
    );
    for (bytes, days) in [(0, 1), (65536, 365), (16, 14)] {
        let config =
            Config::from_toml_str(&format!("[log]\ncall_output_bytes={bytes}\ncalls_keep_days={days}")).unwrap();
        assert_eq!(
            (config.log().call_output_bytes(), config.log().calls_keep_days()),
            (bytes, days)
        );
    }
}

#[test]
fn outside_call_configuration_errors_name_the_key() {
    for (key, value) in [
        ("call_output_bytes", 65537),
        ("calls_keep_days", 0),
        ("calls_keep_days", 366),
    ] {
        let error = Config::from_toml_str(&format!("[log]\n{key}={value}")).unwrap_err();
        let agent_core::config::ConfigError::Parse(source) = error else {
            panic!("expected a configuration parse error")
        };
        assert!(source.message().contains(key), "{source}");
    }
}
