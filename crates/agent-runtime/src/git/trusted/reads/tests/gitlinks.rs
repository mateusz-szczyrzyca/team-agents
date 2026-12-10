//! Submodule refusal and nonrecursive index-read regressions.

use super::*;
use crate::git::trusted::reads::ReadOperation;
use crate::git::{CommitIdentity, Git, TreeState};
use crate::process::ExitReport;

fn submodule() -> Fixture {
    let mut fixture = Fixture::new();
    let source = Fixture::new();
    git(
        &fixture.worktree,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            source.repo.to_str().unwrap(),
            "sm",
        ],
    );
    git(
        &fixture.worktree,
        &["-c", "commit.gpgsign=false", "commit", "-am", "submodule"],
    );
    fixture.head = String::from_utf8(git(&fixture.worktree, &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    fixture
}

#[tokio::test]
async fn dirty_submodule_never_receives_a_clean_certificate() {
    let fixture = submodule();
    fs::write(fixture.worktree.join("sm/payload"), b"dirty submodule\n").unwrap();
    let legacy = Git::new(
        absolute(&fixture.worktree),
        CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
    )
    .without_ambient_config();
    assert!(matches!(legacy.tree_state().await.unwrap(), TreeState::Dirty(_)));
    assert!(matches!(
        fixture.reader(Path::new("/usr/bin/git")).inspect().await,
        Err(ReadError::Gitlink)
    ));
}

#[tokio::test]
async fn submodule_filters_and_redirected_metadata_are_never_executed() {
    for variant in ["original", "redirected", "directory"] {
        let fixture = submodule();
        let sm = fixture.worktree.join("sm");
        let admin = fixture.admin.join("modules/sm");
        let helper = fixture.canary();
        fs::write(admin.join("info/attributes"), b"* filter=canary\n").unwrap();
        git(&sm, &["config", "filter.canary.clean", helper.to_str().unwrap()]);
        git(&sm, &["config", "filter.canary.required", "true"]);
        git(&sm, &["config", "core.worktree", sm.to_str().unwrap()]);
        match variant {
            "original" => {}
            "redirected" => {
                let other = fixture.temp.path().join("attacker-admin");
                fs::rename(&admin, &other).unwrap();
                fs::write(sm.join(".git"), format!("gitdir: {}\n", other.display())).unwrap();
            }
            "directory" => {
                fs::remove_file(sm.join(".git")).unwrap();
                fs::rename(&admin, sm.join(".git")).unwrap();
            }
            _ => panic!("unknown case"),
        }
        fs::write(sm.join("payload"), b"changed\n").unwrap();
        fs::File::open(sm.join("payload"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        let result = fixture.reader(Path::new("/usr/bin/git")).inspect().await;
        assert!(!fixture.temp.path().join("executed").exists(), "variant {variant}");
        assert!(matches!(result, Err(ReadError::Gitlink)), "variant {variant}");
    }
}

#[tokio::test]
async fn unpopulated_and_raw_gitlinks_are_refused_without_gitmodules() {
    for raw in [false, true] {
        let fixture = if raw { Fixture::new() } else { submodule() };
        if raw {
            git(
                &fixture.worktree,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{},raw", fixture.head),
                ],
            );
            git(
                &fixture.worktree,
                &["-c", "commit.gpgsign=false", "commit", "-m", "raw gitlink"],
            );
            fs::create_dir(fixture.worktree.join("raw")).unwrap();
            fs::write(fixture.worktree.join("raw/hidden"), b"hidden\n").unwrap();
        } else {
            git(&fixture.worktree, &["submodule", "deinit", "-f", "sm"]);
            fs::write(fixture.worktree.join("sm/hidden"), b"hidden\n").unwrap();
        }
        assert!(matches!(
            fixture.reader(Path::new("/usr/bin/git")).inspect().await,
            Err(ReadError::Gitlink)
        ));
    }
}

#[tokio::test]
async fn index_listing_failures_and_unknown_modes_fail_closed() {
    for (body, expected) in [
        ("printf '160000\\0'", "gitlink"),
        ("printf '040000\\0'", "index"),
        ("printf 100644", "index"),
        ("exit 7", "exit"),
    ] {
        let fixture = Fixture::new();
        let program = fixture.temp.path().join("index-response");
        fs::write(&program, format!("#!/bin/sh\nfor arg do\ncase \"$arg\" in\nstatus) exit 0;;\nMERGE_HEAD) exit 1;;\nls-files) {body}; exit;;\nesac\ndone\nprintf '{}\\n'\n", fixture.head)).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let result = fixture.reader(&program).inspect().await;
        match expected {
            "gitlink" => assert!(matches!(result, Err(ReadError::Gitlink))),
            "index" => assert!(matches!(result, Err(ReadError::Index))),
            "exit" => assert!(matches!(
                result,
                Err(ReadError::Exit {
                    operation: ReadOperation::Gitlinks,
                    status: ExitReport::Exited { code: 7 }
                })
            )),
            _ => panic!("unknown case"),
        }
    }
}

#[test]
fn read_error_displays_identify_the_failed_operation() {
    assert_eq!(
        ReadError::Exit {
            operation: ReadOperation::Status,
            status: ExitReport::Exited { code: 7 }
        }
        .to_string(),
        "trusted git Status read failed: Exited { code: 7 }"
    );
    assert_eq!(
        ReadError::Truncated {
            operation: ReadOperation::Gitlinks
        }
        .to_string(),
        "trusted git Gitlinks output exceeded its limit"
    );
}
