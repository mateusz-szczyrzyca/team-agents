use super::*;

#[test]
fn writable_ancestors_cannot_reintroduce_the_bus_or_host_inputs() {
    for path in ["/", "/state", "/state/bus", "/state/bus-host", "/state/sockets"] {
        let Err(_) = check_writable(&[path.parse().unwrap()], Path::new("/state")) else {
            panic!("{path} was accepted");
        };
    }
    let Ok(()) = check_writable(
        &["/state/tasks/task".parse().unwrap(), "/work/task".parse().unwrap()],
        Path::new("/state"),
    ) else {
        panic!("task places under the state were refused");
    };
}

#[test]
fn writable_alias_of_protected_parent_is_refused_even_for_missing_children() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    for path in [alias.clone(), alias.join("bus"), alias.join("bus/new")] {
        let Err(error) = check_writable(&[path.to_str().unwrap().parse().unwrap()], &home) else {
            panic!("the writable alias {path:?} of the home was accepted");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

#[test]
fn run_writable_program_directory_is_refused_through_aliases() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("agentbus");
    std::fs::write(&program, "executable fixture").unwrap();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&bin, &alias).unwrap();
    for path in [&bin, &alias] {
        let grant = path.to_str().unwrap().parse().unwrap();
        let Err(error) = check_programs(&[grant], &[&program]) else {
            panic!("the writable program directory {path:?} was accepted");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
    let Ok(()) = check_programs(&["/unrelated/place".parse().unwrap()], &[&program]) else {
        panic!("an unrelated place was refused");
    };
}
