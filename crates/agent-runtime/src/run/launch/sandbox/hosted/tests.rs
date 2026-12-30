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

#[test]
fn a_place_that_cannot_be_resolved_is_named() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    for target in [root.path().join("missing"), root.path().join("żółć")] {
        let path = root.path().join("żółć");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let cause = std::fs::canonicalize(&path).unwrap_err();
        let place: AbsolutePath = path.to_str().unwrap().parse().unwrap();
        let errors = [
            check_writable(&[], &path).unwrap_err(),
            check_writable(std::slice::from_ref(&place), &home).unwrap_err(),
            check_programs(&[], &[&path]).unwrap_err(),
            check_programs(&[place], &[&home]).unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error.kind(), cause.kind());
            assert!(error.to_string().contains(path.to_str().unwrap()), "{error}");
            let context = error.get_ref().unwrap();
            let source = std::error::Error::source(context).unwrap();
            let source = source.downcast_ref::<std::io::Error>().unwrap();
            assert_eq!(source.kind(), cause.kind());
            assert_eq!(source.raw_os_error(), cause.raw_os_error());
        }
        std::fs::remove_file(&path).unwrap();
    }
}
