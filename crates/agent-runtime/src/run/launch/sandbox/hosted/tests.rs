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

#[test]
fn writable_alias_of_protected_parent_is_refused_even_for_missing_children() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    for path in [alias.clone(), alias.join("bus"), alias.join("bus/new")] {
        assert!(check_writable(&[path.to_str().unwrap().parse().unwrap()], &home).is_err());
    }
}
