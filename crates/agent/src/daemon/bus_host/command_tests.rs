use super::*;
use agent_core::config::{CommandLine, SandboxMode};

#[test]
fn regular_and_pool_commands_keep_off_words_and_use_relays_when_sandboxed() {
    for pool in [false, true] {
        let words = if pool {
            vec!["agentbus", "serve", "--agent", "worker", "--task", "request-task"]
        } else {
            vec!["agentbus", "serve", "--agent", "member", "--task", "task"]
        };
        let original = CommandLine::try_from(words.into_iter().map(str::to_owned).collect::<Vec<_>>()).unwrap();
        for mode in [SandboxMode::Off, SandboxMode::Writes, SandboxMode::Full] {
            let command = relay_command(
                &original,
                mode,
                Path::new("/home/example/sockets/bus-task.sock"),
                Path::new("/usr/bin/agent"),
            )
            .unwrap();
            if mode == SandboxMode::Off {
                assert_eq!(command, original);
            } else {
                assert_eq!(command.program().as_path(), Path::new("/usr/bin/agent"));
                assert_eq!(
                    command.args().as_slice(),
                    ["_bus-relay", "/home/example/sockets/bus-task.sock"]
                );
            }
        }
    }
}
