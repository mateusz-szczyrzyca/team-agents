//! Unit tests of the configuration, the bounds and the rate limit of `agent hostctl`.

use std::path::Path;
use std::time::{Duration, Instant};

use super::{HostConfig, NotificationError, RateLimit, TEXT_MAX_BYTES, TITLE_MAX_CHARS, check_notification};
use super::{HostConfigError, HostOutcome, HostReply, HostRequest, HostVerb, RestartMode};

/// A configuration with every key of the design, as `config/hostctl.example.toml` has them.
const DESIGN: &str = r#"
socket = "%t/team-agents-hostctl/hostctl.sock"
agents_home = "/home/you/agents"
units = ["team-agents-daemon.service", "team-agents-web.service"]
origin = "https://example.com/you/team-agents.git"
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

    assert!(
        matches!(result, Err(HostConfigError::Parse { .. })),
        "a key the configuration does not know is refused as a parse error"
    );
}

#[test]
fn the_design_configuration_is_read_with_the_runtime_directory_expanded() {
    let config = HostConfig::from_toml_str(DESIGN, Some(Path::new("/run/user/1000"))).expect("the design");

    assert_eq!(
        config.socket(),
        Path::new("/run/user/1000/team-agents-hostctl/hostctl.sock")
    );
    assert_eq!(config.restarts_per_hour(), 4);
    assert_eq!(config.wait_minutes(), 240);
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
    let text = include_str!("../../../../config/hostctl.example.toml");

    let config = HostConfig::from_toml_str(text, Some(Path::new("/run/user/1000"))).expect("the shipped example");

    assert_eq!(config.restarts_per_hour(), 4);
}

#[test]
fn a_socket_path_without_the_runtime_placeholder_is_taken_as_it_is() {
    let text = DESIGN.replace("%t/team-agents-hostctl/hostctl.sock", "/run/hostctl.sock");

    let config = HostConfig::from_toml_str(&text, None).expect("an absolute socket path needs no runtime directory");

    assert_eq!(config.socket(), Path::new("/run/hostctl.sock"));
}

#[test]
fn a_socket_path_with_the_placeholder_needs_the_runtime_directory() {
    let result = HostConfig::from_toml_str(DESIGN, None);

    assert!(matches!(
        result,
        Err(HostConfigError::NoRuntimeDir { ref socket }) if socket == "%t/team-agents-hostctl/hostctl.sock"
    ));
}

#[test]
fn an_empty_build_command_is_refused() {
    let text = DESIGN.replace("build = [\"make\", \"container-build\"]", "build = []");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::EmptyCommand { key: "build" })));
}

#[test]
fn an_empty_notify_command_is_refused() {
    let text = DESIGN.replace("notify = [\"/home/you/bin/notify-owner\"]", "notify = []");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::EmptyCommand { key: "notify" })));
}

#[test]
fn zero_wait_minutes_is_refused() {
    let text = DESIGN.replace("wait_minutes = 240", "wait_minutes = 0");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::NoWaitTime)));
}

#[test]
fn a_notify_request_round_trips_through_json() {
    let request = HostRequest::Notify {
        title: "Merged".to_owned(),
        text: "Round 2 is merged.".to_owned(),
        from: "supervisor".to_owned(),
    };

    let json = serde_json::to_string(&request).expect("a request serialises");
    let back: HostRequest = serde_json::from_str(&json).expect("the request reads back");

    assert_eq!(
        json,
        r#"{"verb":"notify","title":"Merged","text":"Round 2 is merged.","from":"supervisor"}"#
    );
    assert_eq!(back, request);
}

#[test]
fn a_request_with_an_unknown_field_is_refused() {
    let result = serde_json::from_str::<HostRequest>(r#"{"verb":"status","from":"x","extra":1}"#);

    assert!(result.expect_err("an unknown field").is_data());
}

#[test]
fn a_status_request_without_from_has_an_empty_from() {
    let request: HostRequest = serde_json::from_str(r#"{"verb":"status"}"#).expect("a status request");

    assert_eq!(request.verb(), HostVerb::Status);
    assert_eq!(request.from(), "");
}

#[test]
fn a_reply_is_one_json_object_with_the_outcome_in_snake_case() {
    let reply = HostReply {
        outcome: HostOutcome::Refused,
        text: "a restart runs".to_owned(),
    };

    let json = serde_json::to_string(&reply).expect("a reply serialises");
    let back: HostReply = serde_json::from_str(&json).expect("the reply reads back");

    assert_eq!(json, r#"{"outcome":"refused","text":"a restart runs"}"#);
    assert_eq!(back, reply);
}

#[test]
fn every_verb_has_its_name_as_it_is_written_in_a_request() {
    assert_eq!(HostVerb::Status.name(), "status");
    assert_eq!(HostVerb::Notify.name(), "notify");
}

#[test]
fn the_host_request_round_trips_on_the_wire() {
    let json = r#"{"verb":"host","from":"x"}"#;
    let request: HostRequest = serde_json::from_str(json).expect("a host request reads");
    assert_eq!(request, HostRequest::Host { from: "x".into() });
    assert_eq!(serde_json::to_string(&request).expect("a host request writes"), json);
    assert_eq!(request.verb(), HostVerb::Host);
    assert_eq!(HostVerb::Host.name(), "host");
    assert_eq!(request.from(), "x");
}

#[test]
fn a_host_request_without_from_has_an_empty_from() {
    let request: HostRequest = serde_json::from_str(r#"{"verb":"host"}"#).expect("a host request");
    assert_eq!(request, HostRequest::Host { from: String::new() });
}

#[test]
fn a_notification_with_a_line_break_in_the_title_is_refused() {
    let err = check_notification("two\nlines", "a text").expect_err("a title is one line");

    assert_eq!(err, NotificationError::TitleControl);
}

#[test]
fn zero_restarts_per_hour_is_refused() {
    let text = DESIGN.replace("restarts_per_hour = 4", "restarts_per_hour = 0");

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::NoRestartRate)));
}

#[test]
fn a_notification_text_with_a_control_character_is_refused() {
    for text in ["a\u{0}b", "a\u{1b}[31m red"] {
        let err = check_notification("a title", text).expect_err("a control character in the text");

        assert_eq!(err, NotificationError::TextControl);
    }
}

#[test]
fn a_notification_text_may_have_line_breaks_and_tabs() {
    let result = check_notification("a title", "first line\n\tindented line\r\nlast line");

    assert_eq!(result, Ok(()));
}

#[test]
fn a_restart_request_without_a_mode_waits_for_the_blockers() {
    let request: HostRequest = serde_json::from_str(r#"{"verb":"restart"}"#).expect("a restart request");

    assert!(matches!(
        request,
        HostRequest::Restart {
            mode: RestartMode::Wait,
            ..
        }
    ));
}

#[test]
fn a_restart_request_reads_its_mode() {
    let force: HostRequest = serde_json::from_str(r#"{"verb":"restart","mode":"force"}"#).expect("a forced restart");
    let wait: HostRequest = serde_json::from_str(r#"{"verb":"restart","mode":"wait"}"#).expect("a waiting restart");

    assert!(matches!(
        force,
        HostRequest::Restart {
            mode: RestartMode::Force,
            ..
        }
    ));
    assert!(matches!(
        wait,
        HostRequest::Restart {
            mode: RestartMode::Wait,
            ..
        }
    ));
}

#[test]
fn a_restart_request_with_an_unknown_mode_is_refused() {
    let error = serde_json::from_str::<HostRequest>(r#"{"verb":"restart","mode":"now"}"#)
        .expect_err("a mode that is not wait or force is refused");

    assert!(error.is_data(), "{error}");
}

#[test]
fn a_configuration_without_units_is_refused() {
    let text = DESIGN.replace(
        r#"units = ["team-agents-daemon.service", "team-agents-web.service"]"#,
        "units = []",
    );

    let result = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")));

    assert!(matches!(result, Err(HostConfigError::NoUnits)));
}

#[test]
fn a_restart_counts_from_the_moment_it_runs() {
    let start = Instant::now();
    let hour = Duration::from_secs(3600);
    let mut limit = RateLimit::new(1, hour);

    assert!(limit.has_room(start));
    assert!(limit.admit(start + Duration::from_mins(61)));
    assert!(!limit.has_room(start + Duration::from_secs(3661)));
}

#[test]
fn a_check_of_the_limit_does_not_use_up_a_request() {
    let start = Instant::now();
    let mut limit = RateLimit::new(1, Duration::from_secs(3600));

    assert!(limit.has_room(start));
    assert!(limit.has_room(start));
    assert!(limit.admit(start));
}

#[test]
fn a_configuration_without_an_origin_is_read_with_none() {
    let text = DESIGN.replace("origin = \"https://example.com/you/team-agents.git\"\n", "");
    let config = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000")))
        .expect("the file is read; rebuild refuses the missing origin");
    assert_eq!(config.origin(), None);
}

#[test]
fn an_empty_origin_is_the_same_as_none() {
    let text = DESIGN.replace("origin = \"https://example.com/you/team-agents.git\"", "origin = \"\"");
    let config = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000"))).expect("an empty origin is read");
    assert_eq!(config.origin(), None);
}

#[test]
fn an_origin_that_starts_with_a_dash_is_refused() {
    let text = DESIGN.replace(
        "https://example.com/you/team-agents.git",
        "--upload-pack=touch /tmp/marker",
    );
    assert!(
        matches!(
            HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000"))),
            Err(HostConfigError::BadOrigin { .. })
        ),
        "git would read a dash as an option of its command"
    );
}

#[test]
fn a_configuration_with_the_removed_clone_key_loads_without_an_origin() {
    let text = include_str!("../../tests/fixtures/hostctl-clone-without-origin.toml");

    let config = HostConfig::from_toml_str(text, Some(Path::new("/run/user/1000"))).expect("the old file is read");

    assert_eq!(
        config.origin(),
        None,
        "without an origin rebuild refuses; the file itself still loads"
    );
    assert_eq!(config.ignored_clone(), Some("/home/you/team-agents"));
}
