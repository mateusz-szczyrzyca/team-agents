//! Unit tests of the configuration, the bounds and the rate limit of `agent hostctl`.

use std::path::Path;

use agent_core::hostctl::HostConfig;
use agent_core::hostctl::{NotificationError, RateLimit, TEXT_MAX_BYTES, TITLE_MAX_CHARS, check_notification};
use std::time::{Duration, Instant};

/// A configuration with every key of the design, as `config/hostctl.example.toml` has them.
const DESIGN: &str = r#"
socket = "%t/team-agents-hostctl/hostctl.sock"
agents_home = "/home/you/agents"
units = ["team-agents-daemon.service", "team-agents-web.service"]
clone = "/home/you/team-agents"
image = "localhost/team-agents"
build = ["make", "container-build"]
notify = ["/home/you/bin/notify-owner"]
wait_minutes = 240
restarts_per_hour = 4
allow_force = false
"#;

#[test]
fn the_configuration_refuses_unknown_keys() {
    let text = format!("{DESIGN}\nsocket_mode = 384\n");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(result.is_err(), "a key the configuration does not know is refused");
}

#[test]
fn the_design_configuration_is_read_with_the_runtime_directory_expanded() {
    let config = HostConfig::from_toml_str(DESIGN, Some(Path::new("/run/user/1000"))).expect("the design");

    assert_eq!(
        config.socket,
        Path::new("/run/user/1000/team-agents-hostctl/hostctl.sock")
    );
    assert_eq!(config.restarts_per_hour, 4);
    assert_eq!(config.wait_minutes, 240);
}

#[test]
fn notify_refuses_an_oversized_text() {
    let text = "x".repeat(TEXT_MAX_BYTES + 1);

    let err = check_notification("a title", &text).expect_err("a text over the bound");

    assert_eq!(
        err,
        NotificationError::TextTooLong {
            len: TEXT_MAX_BYTES + 1,
            max: TEXT_MAX_BYTES,
        }
    );
}

#[test]
fn notify_refuses_an_oversized_title() {
    let title = "t".repeat(TITLE_MAX_CHARS + 1);

    let err = check_notification(&title, "a text").expect_err("a title over the bound");

    assert_eq!(
        err,
        NotificationError::TitleTooLong {
            len: TITLE_MAX_CHARS + 1,
            max: TITLE_MAX_CHARS,
        }
    );
}

#[test]
fn notify_is_rate_limited() {
    let start = Instant::now();
    let mut limit = RateLimit::new(30, Duration::from_secs(3600));
    for _ in 0..30 {
        assert!(limit.admit(start), "the first 30 requests of the hour are admitted");
    }

    assert!(!limit.admit(start), "the 31st request within an hour is refused");
    assert!(
        limit.admit(start + Duration::from_secs(3600)),
        "an hour later the window is free again"
    );
}

#[test]
fn the_example_configuration_of_the_repository_is_read() {
    let text = include_str!("../../../../../config/hostctl.example.toml");

    let config = HostConfig::from_toml_str(text, Some(Path::new("/run/user/1000"))).expect("the shipped example");

    assert_eq!(config.restarts_per_hour, 4);
}
