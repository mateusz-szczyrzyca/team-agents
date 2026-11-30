//! Classification contract for investigation delivery refusals.
use super::is_refusal;
use agent_runtime::agentbus::{AgentBusError, BusCommand, FailureClass};

#[test]
fn only_domain_refusals_can_be_deferred_on_first_delivery() {
    for (code, expected) in [
        (2, true),
        (3, true),
        (4, true),
        (5, true),
        (6, true),
        (7, true),
        (8, false),
        (9, false),
        (10, false),
        (1, false),
    ] {
        let error = AgentBusError::Failed {
            command: BusCommand::Send,
            exit_code: code,
            class: FailureClass::from_exit_code(code),
            message: String::new(),
        };
        assert_eq!(is_refusal(&error), expected, "{code}");
    }
    assert!(!is_refusal(&AgentBusError::Killed {
        command: BusCommand::Send,
        signal: 9
    }));
}
