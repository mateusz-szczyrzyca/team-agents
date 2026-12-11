//! Small repository verification lifecycle and cache policies.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Config, EnvName, Program};
use agent_core::state::CommitId;

use super::{VerificationCheckout, VerificationRequest};
use crate::process::ProcessSpec;
use crate::sandbox::KernelSupport;

fn absolute(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().expect("UTF-8 fixture path")).expect("absolute path")
}

async fn git(path: &Path, args: &[&str]) -> String {
    let output = tokio::process::Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(path)
        .output()
        .await
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8(output.stderr).expect("git diagnostic")
    );
    String::from_utf8(output.stdout).expect("git output").trim().to_owned()
}

#[tokio::test]
async fn verification_uses_pinned_detached_sources_and_private_environment_for_both_cache_policies() {
    for keep in [false, true] {
        let fixture = tempfile::tempdir_in("/tmp").expect("fixture");
        let source = fixture.path().join("source");
        std::fs::create_dir(&source).expect("source directory");
        git(&source, &["init", "-q"]).await;
        std::fs::write(source.join("README"), "pinned").expect("tracked source");
        git(&source, &["add", "README"]).await;
        git(&source, &["commit", "-qm", "Initial"]).await;
        let head: CommitId = git(&source, &["rev-parse", "HEAD"]).await.parse().expect("commit");
        std::fs::write(source.join("README"), "live change").expect("live change");
        std::fs::write(source.join("untracked"), "not committed").expect("untracked");
        let config = Config::from_toml_str(&format!(
            "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\nkeep_target = {keep}\n"
        )).expect("policy");
        let root = fixture.path().join("verify/task");
        let request = |round: u32| VerificationRequest {
            directory: absolute(&root.join(round.to_string())),
            source: absolute(&source),
            head: head.clone(),
            policy: *config.verify(),
            test_lock: absolute(&fixture.path().join("test.lock")),
            temporary_root: absolute(fixture.path()),
            support: KernelSupport::NoLandlock,
        };
        let mut previous_directory = None;
        for round in 0..2 {
            let verification = VerificationCheckout::prepare(request(round)).await.expect("prepare");
            let directory = verification.directory().as_path().to_path_buf();
            assert_ne!(verification.checkout(), &absolute(&source));
            assert_eq!(
                std::fs::read_to_string(verification.checkout().as_path().join("README")).expect("checkout source"),
                "pinned"
            );
            assert_eq!(
                git(verification.checkout().as_path(), &["rev-parse", "HEAD"]).await,
                head.as_str()
            );
            assert_eq!(
                git(verification.checkout().as_path(), &["branch", "--show-current"]).await,
                ""
            );
            assert_eq!(
                git(verification.checkout().as_path(), &["status", "--porcelain"]).await,
                ""
            );
            assert!(!verification.checkout().as_path().join("untracked").exists());
            if let Some(previous) = &previous_directory {
                assert_ne!(&directory, previous);
            }
            let spec = verification
                .process_spec(
                    ProcessSpec {
                        program: Program::from_str("/bin/true").expect("program"),
                        args: vec![],
                        env: BTreeMap::new(),
                        working_dir: absolute(&source),
                        stdout_file: fixture.path().join("stdout"),
                        stderr_file: fixture.path().join("stderr"),
                    },
                    &absolute(Path::new("/bin")),
                )
                .expect("spec");
            assert_eq!(&spec.working_dir, verification.checkout());
            let mut paths = BTreeMap::new();
            for variable in [
                "CARGO_TARGET_DIR",
                "CARGO_HOME",
                "GOCACHE",
                "GOPATH",
                "XDG_CACHE_HOME",
                "TMPDIR",
            ] {
                let value = spec
                    .env
                    .get(&EnvName::from_str(variable).expect("environment name"))
                    .expect("private environment");
                let path = Path::new(value);
                assert!(path.is_dir(), "{variable}");
                if variable == "TMPDIR" {
                    assert!(!path.starts_with(&root));
                } else {
                    assert!(path.starts_with(&directory));
                }
                paths.insert(variable, path.to_path_buf());
            }
            assert_eq!(spec.program.as_path(), Path::new("/bin/true"));
            let marker = paths["CARGO_TARGET_DIR"].join("previous-build");
            assert_eq!(marker.exists(), keep && round == 1);
            let cargo_marker = paths["CARGO_HOME"].join("previous-download");
            assert_eq!(cargo_marker.exists(), keep && round == 1);
            std::fs::write(marker, "build").expect("build marker");
            std::fs::write(cargo_marker, "download").expect("cargo marker");
            verification.close().await.expect("cleanup");
            assert!(!directory.exists());
            assert!(!paths["TMPDIR"].exists());
            previous_directory = Some(directory);
        }
        assert_eq!(
            std::fs::read_to_string(source.join("README")).expect("live source"),
            "live change"
        );
        assert_eq!(git(&source, &["rev-parse", "HEAD"]).await, head.as_str());
        assert_eq!(
            git(&source, &["worktree", "list", "--porcelain"])
                .await
                .matches("worktree ")
                .count(),
            1
        );
    }
}
