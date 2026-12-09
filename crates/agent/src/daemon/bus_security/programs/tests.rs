//! Executable selection regressions using isolated filesystem fixtures.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::{BusPrograms, ResolveError, resolve_in, resolve_programs};

fn executable(path: &Path) {
    fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn selects_absolute_system_programs_and_resolves_daemon_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let system = temp.path().join("system");
    fs::create_dir(&system).unwrap();
    let agent = temp.path().join("agent");
    executable(&agent);
    executable(&system.join("git"));
    executable(&system.join("setsid"));
    let link = temp.path().join("agent-link");
    symlink(&agent, &link).unwrap();

    let actual = resolve_in(&link, &[], &[&temp.path().join("missing"), &system]).unwrap();

    assert_eq!(
        actual,
        BusPrograms {
            agent,
            git: system.join("git"),
            setsid: system.join("setsid")
        }
    );
}

#[test]
fn refuses_every_program_in_a_writable_directory_including_symlink_targets() {
    for name in ["agent", "git", "setsid"] {
        for redirected in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let writable = temp.path().join("writable");
            let system = temp.path().join("system");
            fs::create_dir(&writable).unwrap();
            fs::create_dir(&system).unwrap();
            let agent_dir = system.join("agent-bin");
            let git_dir = system.join("git-bin");
            let setsid_dir = system.join("setsid-bin");
            for dir in [&agent_dir, &git_dir, &setsid_dir] {
                fs::create_dir(dir).unwrap();
            }
            let agent = agent_dir.join("agent");
            executable(&agent);
            executable(&git_dir.join("git"));
            executable(&setsid_dir.join("setsid"));
            let directory = match name {
                "agent" => &agent_dir,
                "git" => &git_dir,
                "setsid" => &setsid_dir,
                _ => panic!("unknown program"),
            };
            let refused = if redirected {
                let target = writable.join(name);
                executable(&target);
                fs::remove_file(directory.join(name)).unwrap();
                symlink(&target, directory.join(name)).unwrap();
                target
            } else {
                directory.join(name)
            };
            let root = if redirected { writable } else { directory.clone() };
            let result = resolve_in(&agent, &[root], &[&git_dir, &setsid_dir]);

            assert!(matches!(result, Err(ResolveError::Writable { path }) if path == refused));
        }
    }
}

#[test]
fn refuses_invalid_candidates_and_never_skips_an_unsafe_first_match() {
    for mode in ["relative", "directory", "not-executable", "missing", "missing-root"] {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("agent");
        executable(&agent);
        executable(&temp.path().join("setsid"));
        let git = temp.path().join("git");
        match mode {
            "directory" => fs::create_dir(&git).unwrap(),
            "not-executable" => fs::write(&git, b"not executable").unwrap(),
            "relative" | "missing-root" => executable(&git),
            "missing" => (),
            _ => panic!("unknown fixture"),
        }
        let selected = if mode == "relative" {
            Path::new("relative-agent")
        } else {
            &agent
        };
        let roots: Vec<PathBuf> = if mode == "missing-root" {
            vec![temp.path().join("missing-root")]
        } else {
            vec![]
        };
        let result = resolve_in(selected, &roots, &[temp.path()]);

        match mode {
            "relative" => assert!(matches!(result, Err(ResolveError::Invalid { path }) if path == selected)),
            "directory" | "not-executable" => {
                assert!(matches!(result, Err(ResolveError::Invalid { path }) if path == git));
            }
            "missing" => assert!(
                matches!(result, Err(ResolveError::Inspect { path, source }) if path == git && source.kind() == std::io::ErrorKind::NotFound)
            ),
            "missing-root" => assert!(
                matches!(result, Err(ResolveError::Inspect { path, source }) if path == roots[0] && source.kind() == std::io::ErrorKind::NotFound)
            ),
            _ => panic!("unknown fixture"),
        }
    }
}

#[test]
fn startup_resolver_rejects_a_relative_daemon_before_searching_system_programs() {
    let result = resolve_programs(Path::new("relative-agent"), &[]);

    assert!(matches!(result, Err(ResolveError::Invalid { path }) if path == Path::new("relative-agent")));
}

#[test]
fn refuses_an_unsafe_first_system_match_instead_of_searching_a_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let agent = temp.path().join("agent");
    executable(&agent);
    fs::write(first.join("git"), b"not executable").unwrap();
    executable(&second.join("git"));
    executable(&second.join("setsid"));

    let result = resolve_in(&agent, &[], &[&first, &second]);

    assert!(matches!(result, Err(ResolveError::Invalid { path }) if path == first.join("git")));
}

#[test]
fn refuses_writable_symlink_entries_through_aliases_parent_steps_and_hops() {
    for variant in ["alias", "parent", "hop", "direct"] {
        let temp = tempfile::tempdir().unwrap();
        let writable = temp.path().join("writable");
        let system = temp.path().join("system");
        fs::create_dir(&writable).unwrap();
        fs::create_dir(&system).unwrap();
        let trusted = system.join("agent");
        executable(&trusted);
        executable(&system.join("git"));
        executable(&system.join("setsid"));
        let unsafe_link = writable.join("agent-link");
        symlink(&trusted, &unsafe_link).unwrap();
        let alias = temp.path().join("alias");
        symlink(&writable, &alias).unwrap();
        let candidate = match variant {
            "alias" => alias.join("agent-link"),
            "parent" => system.join("../writable/agent-link"),
            "hop" => {
                let hop = system.join("hop");
                symlink(&alias.join("agent-link"), &hop).unwrap();
                hop
            }
            "direct" => unsafe_link.clone(),
            _ => panic!("unknown variant"),
        };

        let result = resolve_in(&candidate, std::slice::from_ref(&writable), &[&system]);

        assert!(
            matches!(result, Err(ResolveError::Writable { path }) if path.starts_with(&writable)),
            "variant {variant}"
        );
    }
}

#[test]
fn refuses_cyclic_executable_symlinks_with_a_bounded_failure() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    symlink(&second, &first).unwrap();
    symlink(&first, &second).unwrap();

    let result = resolve_in(&first, &[], &[]);

    assert!(matches!(result, Err(ResolveError::Inspect { source, .. }) if source.raw_os_error() == Some(40)));
}
