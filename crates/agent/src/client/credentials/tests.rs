//! Credential choice without mutating the process environment.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

use super::*;
use crate::environment::{RUN_TASK_VARIABLE, RUN_TOKEN_VARIABLE};
use crate::fixtures::task;

#[tokio::test]
async fn credentials_follow_complete_run_variables_and_canonical_home_identity() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let other = root.path().join("other");
    let alias = root.path().join("alias");
    tokio::fs::create_dir(&home).await.unwrap();
    tokio::fs::create_dir(&other).await.unwrap();
    std::os::unix::fs::symlink(&home, &alias).unwrap();
    tokio::fs::write(home.join("control.token"), "owner-secret")
        .await
        .unwrap();
    let complete = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("run-secret".into()),
        home: Some(home.clone()),
        supervisor: None,
    };
    for (name, run, expected) in [
        ("complete", complete.clone(), Client::Run { task: task(1) }),
        (
            "alias",
            RunEnvironment {
                home: Some(alias),
                ..complete.clone()
            },
            Client::Run { task: task(1) },
        ),
        (
            "missing task",
            RunEnvironment {
                task: None,
                ..complete.clone()
            },
            Client::Cli,
        ),
        (
            "missing token",
            RunEnvironment {
                token: None,
                ..complete.clone()
            },
            Client::Cli,
        ),
        (
            "missing home",
            RunEnvironment {
                home: None,
                ..complete.clone()
            },
            Client::Cli,
        ),
        (
            "different home",
            RunEnvironment {
                home: Some(other),
                ..complete
            },
            Client::Cli,
        ),
        ("outside run", RunEnvironment::default(), Client::Cli),
    ] {
        let token = match &expected {
            Client::Run { .. } => "run-secret",
            Client::Cli => "owner-secret",
            Client::Dashboard { .. } => panic!("table contains no dashboard identity"),
        };
        assert_eq!(
            select(&home, &run, Client::Cli).await.unwrap(),
            (expected, Some(ControlToken::new(token.to_owned()))),
            "{name}"
        );
    }
}

#[tokio::test]
async fn own_run_does_not_read_an_unreadable_owner_token() {
    let dir = tempfile::tempdir().unwrap();
    tokio::fs::create_dir(dir.path().join("control.token")).await.unwrap();
    let run = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("run-secret".into()),
        home: Some(dir.path().to_owned()),
        supervisor: None,
    };
    assert_eq!(
        select(dir.path(), &run, Client::Cli).await.unwrap(),
        (
            Client::Run { task: task(1) },
            Some(ControlToken::new("run-secret".to_owned()))
        )
    );
    assert!(!format!("{run:?}").contains("run-secret"));
}

#[tokio::test]
async fn missing_owner_token_is_compatible_but_unreadable_token_names_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let run = RunEnvironment::default();
    assert_eq!(
        select(dir.path(), &run, Client::Cli).await.unwrap(),
        (Client::Cli, None)
    );
    let path = dir.path().join("control.token");
    tokio::fs::create_dir(&path).await.unwrap();
    let error = select(dir.path(), &run, Client::Cli).await.unwrap_err();
    assert!(matches!(error, CredentialError::Read { path: failed, .. } if failed == path));
}

#[tokio::test]
async fn unresolved_home_and_invalid_matching_run_identity_are_reported_without_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let run = RunEnvironment {
        task: Some(task(1).to_string().into()),
        token: Some("secret-do-not-print".into()),
        home: Some(dir.path().to_owned()),
        supervisor: None,
    };
    let missing = dir.path().join("missing");
    let error = select(&missing, &run, Client::Cli).await.unwrap_err();
    assert!(matches!(error, CredentialError::Home { path, .. } if path == missing));
    let absent = RunEnvironment {
        home: Some(missing.clone()),
        ..run.clone()
    };
    let error = select(dir.path(), &absent, Client::Cli).await.unwrap_err();
    assert!(matches!(error, CredentialError::Home { path, .. } if path == missing));
    let bad_task = RunEnvironment {
        task: Some("invalid-task".into()),
        ..run.clone()
    };
    assert!(matches!(
        select(dir.path(), &bad_task, Client::Cli).await.unwrap_err(),
        CredentialError::Task(_)
    ));
    let non_text = OsString::from_vec(vec![255]);
    for (variables, name) in [
        (
            RunEnvironment {
                task: Some(non_text.clone()),
                ..run.clone()
            },
            RUN_TASK_VARIABLE,
        ),
        (
            RunEnvironment {
                token: Some(non_text),
                ..run
            },
            RUN_TOKEN_VARIABLE,
        ),
    ] {
        let error = select(dir.path(), &variables, Client::Cli).await.unwrap_err();
        assert!(matches!(&error, CredentialError::NotText { variable } if *variable == name));
        assert!(!format!("{error:?}").contains("secret-do-not-print"));
    }
}

#[tokio::test]
async fn owner_token_contents_are_preserved_and_invalid_or_oversized_files_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.token");
    for value in ["", "秘密-token\n"] {
        tokio::fs::write(&path, value).await.unwrap();
        assert_eq!(
            select(dir.path(), &RunEnvironment::default(), Client::Cli)
                .await
                .unwrap(),
            (Client::Cli, Some(ControlToken::new(value.to_owned())))
        );
    }
    for contents in [vec![255], vec![b'a'; 4097]] {
        tokio::fs::write(&path, contents).await.unwrap();
        let error = select(dir.path(), &RunEnvironment::default(), Client::Cli)
            .await
            .unwrap_err();
        assert!(matches!(error, CredentialError::Read { path: failed, source }
            if failed == path && source.kind() == io::ErrorKind::InvalidData));
    }
}

#[tokio::test]
async fn owner_token_at_the_exact_byte_limit_is_preserved_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let token = "a".repeat(4096);
    tokio::fs::write(dir.path().join("control.token"), &token)
        .await
        .unwrap();
    assert_eq!(
        select(dir.path(), &RunEnvironment::default(), Client::Cli)
            .await
            .unwrap(),
        (Client::Cli, Some(ControlToken::new(token)))
    );
}

#[tokio::test]
async fn credentials_of_a_supervisor_come_from_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = dir.path().join("supervisors").join("alpha");
    tokio::fs::create_dir_all(&supervisor).await.unwrap();
    tokio::fs::write(supervisor.join("token"), "supervisor-secret")
        .await
        .unwrap();
    // A task's credential beside the supervisor's directory is not answered; the supervisor trades on its own.
    tokio::fs::write(dir.path().join("control.token"), "owner-secret")
        .await
        .unwrap();
    let run = RunEnvironment {
        supervisor: Some(supervisor),
        ..RunEnvironment::default()
    };
    assert_eq!(
        select(dir.path(), &run, Client::Cli).await.unwrap(),
        (Client::Cli, Some(ControlToken::new("supervisor-secret".to_owned())))
    );
}

#[tokio::test]
async fn a_supervisor_directory_without_its_token_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = dir.path().join("supervisors").join("alpha");
    tokio::fs::create_dir_all(&supervisor).await.unwrap();
    let run = RunEnvironment {
        supervisor: Some(supervisor.clone()),
        ..RunEnvironment::default()
    };
    let error = select(dir.path(), &run, Client::Cli).await.unwrap_err();
    assert!(
        matches!(error, CredentialError::Supervisor { dir: ref found, .. } if *found == supervisor),
        "{error}"
    );
}

#[tokio::test]
async fn a_supervisor_token_that_exceeds_the_limit_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = dir.path().join("supervisors").join("alpha");
    tokio::fs::create_dir_all(&supervisor).await.unwrap();
    tokio::fs::write(supervisor.join("token"), "a".repeat(4097))
        .await
        .unwrap();
    let run = RunEnvironment {
        supervisor: Some(supervisor.clone()),
        ..RunEnvironment::default()
    };
    let error = select(dir.path(), &run, Client::Cli).await.unwrap_err();
    assert!(
        matches!(&error, CredentialError::Supervisor { dir: found, source }
            if *found == supervisor && source.kind() == io::ErrorKind::InvalidData),
        "{error}"
    );
}

#[test]
fn the_supervisor_socket_lies_beside_the_supervisors_directory() {
    let home = std::path::Path::new("/agents-home");
    let socket = home.join("supervisor-socket").join("supervisor.sock");
    assert_eq!(supervisor_socket_path(&home.join("supervisors").join("alpha")), socket);
}

#[test]
fn a_supervisor_directory_with_fewer_than_two_parents_keeps_the_socket_beside_it() {
    for directory in [Path::new("alpha"), Path::new("/alpha"), Path::new("")] {
        let expected = directory.join("supervisor-socket").join("supervisor.sock");
        assert_eq!(supervisor_socket_path(directory), expected, "{directory:?}");
    }
}
