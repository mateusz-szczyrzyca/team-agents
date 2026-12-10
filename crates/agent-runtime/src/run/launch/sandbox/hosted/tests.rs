use super::*;

#[test]
fn writable_ancestors_cannot_reintroduce_the_bus_or_host_inputs() {
    for path in ["/", "/state", "/state/bus", "/state/bus-host", "/state/sockets"] {
        assert!(
            check_writable(&[path.parse().unwrap()], Path::new("/state")).is_err(),
            "{path}"
        );
    }
    assert!(
        check_writable(
            &["/state/tasks/task".parse().unwrap(), "/work/task".parse().unwrap()],
            Path::new("/state")
        )
        .is_ok()
    );
}
