//! Unit tests of the configuration, the bounds and the rate limit of `agent hostctl`.

use std::path::Path;

use agent_core::hostctl::HostConfig;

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

    assert_eq!(config.socket, Path::new("/run/user/1000/team-agents-hostctl/hostctl.sock"));
    assert_eq!(config.restarts_per_hour, 4);
    assert_eq!(config.wait_minutes, 240);
}
