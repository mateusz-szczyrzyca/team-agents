use super::*;

#[test]
fn hosted_bus_is_neither_a_writable_nor_a_readable_place() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let bus: AbsolutePath = "/agents/bus".parse().unwrap();
        let task: AbsolutePath = "/agents/tasks/t".parse().unwrap();
        let socket: AbsolutePath = "/agents/sockets/bus-t.sock".parse().unwrap();
        let rules = SandboxRules {
            version: SANDBOX_RULES_VERSION,
            executable: None,
            writable_no_remove: Vec::new(),
            writable: vec![bus.clone(), task.clone()],
            readable: (mode == SandboxMode::Full).then(|| vec![bus.clone()]),
            scopes: vec![],
            connectable: vec![],
            teammate_readable: vec![],
        }
        .without_place(bus.as_path())
        .with_connectable(socket.clone());
        assert_eq!(rules.writable(), &[task]);
        assert!(!rules.readable().unwrap_or(&[]).contains(&bus));
        assert_eq!(rules.connectable(), &[socket]);
    }
}
