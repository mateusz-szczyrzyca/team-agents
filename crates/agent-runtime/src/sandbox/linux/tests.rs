//! Tests of the writable-grant check against the CLI's default directories, on a fake `HOME` in a temporary directory.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use landlock::PathFd;
use rustix::fs::{Stat, fstat};

use super::{check_protected_cli_places, open_teammate_entry};
use crate::sandbox::SandboxApplyError;

/// Opens `path` the way Landlock does, and returns the descriptor with its metadata.
fn open_grant(path: &Path) -> (PathFd, Stat) {
    let fd = PathFd::new(path).expect("open the grant");
    let stat = fstat(&fd).expect("stat the grant");
    (fd, stat)
}

/// Runs the check for a grant at `grant` under the fake `home`, and returns the directory it refuses, if any.
fn refused_directory(home: &Path, grant: &Path) -> Option<PathBuf> {
    let (fd, stat) = open_grant(grant);
    match check_protected_cli_places(home, grant, &fd, &stat) {
        Ok(()) => None,
        Err(SandboxApplyError::ProtectedCliDirectory { path, directory, .. }) => {
            assert_eq!(path, grant, "the refusal names the grant");
            Some(directory)
        }
        Err(other) => panic!("expected ProtectedCliDirectory for {grant:?}, got {other:?}"),
    }
}

#[test]
fn refuses_a_link_to_the_claude_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir(home.join(".claude")).expect("create the default directory");
    symlink(home.join(".claude"), home.join("work")).expect("link the grant");

    let refused = refused_directory(home, &home.join("work"));

    assert_eq!(refused, Some(home.join(".claude")));
}

#[test]
fn refuses_the_protected_directory_itself() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir(home.join(".opencode")).expect("create the binary directory");

    let refused = refused_directory(home, &home.join(".opencode"));

    assert_eq!(refused, Some(home.join(".opencode")));
}

#[test]
fn refuses_a_grant_inside_a_protected_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir_all(home.join(".claude/sub")).expect("create a directory below the default");

    let refused = refused_directory(home, &home.join(".claude/sub"));

    assert_eq!(refused, Some(home.join(".claude")));
}

#[test]
fn refuses_a_grant_that_contains_a_protected_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir(home.join(".codex")).expect("create the default directory");

    let refused = refused_directory(home, home);

    // Every protected directory lies inside this grant, the missing ones included, so the refusal may name any of them.
    let directory = refused.expect("a grant that contains a protected directory is refused");
    assert!(
        agent_core::sandbox::protected_cli_directories(home).contains(&directory),
        "the refusal names a protected directory, got {directory:?}"
    );
}

#[test]
fn refuses_a_link_to_a_protected_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::write(home.join(".claude.json"), "{}").expect("create the state file");
    symlink(home.join(".claude.json"), home.join("state")).expect("link the grant");

    let refused = refused_directory(home, &home.join("state"));

    assert_eq!(refused, Some(home.join(".claude.json")));
}

#[test]
fn accepts_an_ordinary_directory_under_home() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir(home.join(".claude")).expect("create the default directory");
    fs::create_dir(home.join("work")).expect("create an ordinary directory");
    let (fd, stat) = open_grant(&home.join("work"));

    let Ok(()) = check_protected_cli_places(home, &home.join("work"), &fd, &stat) else {
        panic!("an ordinary directory under HOME is not a protected place");
    };
}

#[test]
fn accepts_a_directory_whose_name_only_starts_like_a_protected_one() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir(home.join(".claude")).expect("create the default directory");
    fs::create_dir(home.join(".claude-comp")).expect("create a sibling directory");
    let (fd, stat) = open_grant(&home.join(".claude-comp"));

    let Ok(()) = check_protected_cli_places(home, &home.join(".claude-comp"), &fd, &stat) else {
        panic!("a sibling whose name only starts like a protected directory is not one of them");
    };
}

#[test]
fn a_teammate_entry_replaced_by_a_link_after_the_listing_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let entry = dir.path().join("split-proposal-1.json");
    fs::create_dir(&entry).expect("the listed entry");
    assert!(
        open_teammate_entry(&entry).expect("open the listed entry").is_some(),
        "the listed entry is opened"
    );

    let elsewhere = dir.path().join("tmp");
    fs::create_dir(&elsewhere).expect("the private directory of another task");
    fs::remove_dir(&entry).expect("remove the listed entry");
    symlink(&elsewhere, &entry).expect("replace the entry with a link");

    let err = open_teammate_entry(&entry).expect_err("a link is refused");
    assert!(
        matches!(&err, SandboxApplyError::TeammateEntryIsLink { path } if *path == entry),
        "the link is refused by its path, got {err:?}"
    );
}

// #875: the run's own CLI state (agy's `~/.gemini`) passes the check, with everything inside it; every other protected
// directory is still refused, also through a link.
#[test]
fn accepts_the_runs_own_cli_state_and_still_refuses_the_others() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir_all(home.join(".gemini/antigravity-cli")).expect("create the gemini home");
    fs::create_dir(home.join(".claude")).expect("create the claude directory");
    symlink(home.join(".claude"), home.join("work")).expect("link a grant to the claude directory");
    let own =
        [agent_core::config::AbsolutePath::try_from(home.join(".gemini").display().to_string()).expect("absolute")];

    for grant in [home.join(".gemini"), home.join(".gemini/antigravity-cli")] {
        let (fd, stat) = open_grant(&grant);
        let Ok(()) = super::check_protected_cli_places_except(home, &grant, &fd, &stat, &own) else {
            panic!("the run's own CLI state {grant:?} is writable");
        };
    }
    for grant in [home.join(".claude"), home.join("work")] {
        let (fd, stat) = open_grant(&grant);
        match super::check_protected_cli_places_except(home, &grant, &fd, &stat, &own) {
            Err(SandboxApplyError::ProtectedCliDirectory { directory, .. }) => {
                assert_eq!(directory, home.join(".claude"), "{grant:?}");
            }
            other => panic!("expected the claude directory refused for {grant:?}, got {other:?}"),
        }
    }
}

// #875: without the exemption of its own run, `~/.gemini` stays a protected directory.
#[test]
fn the_gemini_home_stays_protected_for_the_other_runs() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path();
    fs::create_dir(home.join(".gemini")).expect("create the gemini home");

    assert_eq!(
        refused_directory(home, &home.join(".gemini")),
        Some(home.join(".gemini"))
    );
}
