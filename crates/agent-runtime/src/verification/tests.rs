//! Small repository verification lifecycle and cache policies.

use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Config, EnvName, Program};
use agent_core::state::CommitId;

use super::{VERIFICATION_TEMP_PREFIX, VerificationCheckout, VerificationRequest};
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
        let fixture = tempfile::tempdir().expect("fixture");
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
                        remove: Vec::new(),
                    },
                    &absolute(Path::new("/bin")),
                )
                .expect("spec");
            assert_eq!(&spec.working_dir, verification.checkout());
            let paths = checked_environment(&spec, &root, &directory);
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

async fn sandbox_request(fixture: &Path, support: KernelSupport) -> VerificationRequest {
    let source = fixture.join("source");
    std::fs::create_dir(&source).expect("source");
    git(&source, &["init", "-q"]).await;
    std::fs::write(source.join("README"), "committed").expect("source file");
    git(&source, &["add", "README"]).await;
    git(&source, &["commit", "-qm", "Initial"]).await;
    let config = Config::from_toml_str(
        r#"[agents.codex]
cli = "codex"
[tiers]
normal = ["codex"]
"#,
    )
    .expect("defaults");
    VerificationRequest {
        directory: absolute(&fixture.join("verify/task/1")),
        source: absolute(&source),
        head: git(&source, &["rev-parse", "HEAD"]).await.parse().expect("head"),
        policy: *config.verify(),
        test_lock: absolute(&fixture.join("machine.lock")),
        temporary_root: absolute(fixture),
        support,
    }
}

#[tokio::test]
async fn verification_refuses_before_creating_a_checkout_when_landlock_is_unavailable() {
    let fixture = tempfile::tempdir().expect("fixture");
    let request = sandbox_request(fixture.path(), KernelSupport::NoLandlock).await;
    let directory = request.directory.clone();
    let result = VerificationCheckout::prepare(request).await;
    assert!(matches!(
        result,
        Err(super::VerificationError::SandboxUnavailable {
            source: crate::sandbox::SandboxUnavailableError::NoLandlock,
        })
    ));
    assert!(!directory.as_path().exists());
}

#[tokio::test]
async fn verification_wraps_the_command_with_daemon_rules_and_machine_lock_places() {
    use crate::sandbox::{LandlockCapabilities, SupportedScopes};
    let fixture = tempfile::tempdir().expect("fixture");
    let support = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: true,
            abstract_sockets: true,
            unix_paths: true,
        },
    });
    let request = sandbox_request(fixture.path(), support).await;
    let lock = request.test_lock.clone();
    let verification = VerificationCheckout::prepare(request).await.expect("prepare");
    let spec = verification
        .process_spec(
            ProcessSpec {
                program: Program::from_str("/bin/sh").expect("program"),
                args: vec!["-c".into(), "printf checked".into()],
                env: BTreeMap::new(),
                working_dir: absolute(fixture.path()),
                stdout_file: fixture.path().join("stdout"),
                stderr_file: fixture.path().join("stderr"),
                remove: Vec::new(),
            },
            &absolute(Path::new("/daemon/bin")),
        )
        .expect("wrapped spec");
    assert_eq!(spec.program.as_path(), Path::new("/daemon/bin/agent"));
    let rules_path = verification.directory().as_path().join("sandbox-rules.json");
    assert_eq!(
        spec.args,
        vec![
            "sandbox-exec",
            "--rules",
            rules_path.to_str().expect("UTF-8"),
            "--",
            "/bin/sh",
            "-c",
            "printf checked"
        ]
    );
    let rules: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&rules_path).expect("daemon rules")).expect("JSON");
    let tmp = spec
        .env
        .get(&EnvName::from_str("TMPDIR").expect("name"))
        .expect("TMPDIR");
    assert_eq!(
        rules,
        serde_json::json!({
            "version": 1,
            "writable": [verification.directory().as_path(), Path::new(tmp), Path::new("/dev/null"), lock.as_path(),
                PathBuf::from(format!("{}.queue", lock.as_path().display())), PathBuf::from(format!("{}.progress", lock.as_path().display())), agent_core::sandbox::cli_socket_root()],
            "readable": null, "connectable": [], "scopes": ["signals", "abstract_sockets", "unix_paths"]
        })
    );
    assert!(lock.as_path().is_file());
    assert!(PathBuf::from(format!("{}.queue", lock.as_path().display())).is_dir());
    assert!(PathBuf::from(format!("{}.progress", lock.as_path().display())).is_file());
    verification.close().await.expect("cleanup");
}

#[tokio::test]
async fn verification_names_its_temporary_directory_for_sqlite_too() {
    let fixture = tempfile::tempdir().expect("fixture");
    let mut request = sandbox_request(fixture.path(), KernelSupport::NoLandlock).await;
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .expect("policy");
    request.policy = *config.verify();
    let verification = VerificationCheckout::prepare(request).await.expect("prepare");
    let spec = verification
        .process_spec(
            ProcessSpec {
                program: Program::from_str("/bin/true").expect("program"),
                args: vec![],
                env: BTreeMap::new(),
                working_dir: absolute(fixture.path()),
                stdout_file: fixture.path().join("stdout"),
                stderr_file: fixture.path().join("stderr"),
                remove: Vec::new(),
            },
            &absolute(Path::new("/bin")),
        )
        .expect("spec");
    let temporary = spec.env.get(&EnvName::from_str("TMPDIR").expect("name")).cloned();
    let sqlite = spec
        .env
        .get(&EnvName::from_str("SQLITE_TMPDIR").expect("name"))
        .cloned();
    assert_eq!(sqlite, temporary);
    assert!(sqlite.is_some());
    verification.close().await.expect("cleanup");
}

#[tokio::test]
async fn verification_temporary_directory_leaves_room_for_a_nested_runs_tmpdir() {
    let fixture = tempfile::tempdir().expect("fixture");
    let mut request = sandbox_request(fixture.path(), KernelSupport::NoLandlock).await;
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .expect("policy");
    request.policy = *config.verify();
    let verification = VerificationCheckout::prepare(request).await.expect("prepare");
    let name = verification
        .temporary()
        .as_path()
        .file_name()
        .expect("temporary directory name");
    let production_temp = Path::new("/tmp").join(name);
    let nested_tmpdir = agent_core::sandbox::cli_socket_root_in(&production_temp).join("task-20261209-100000-a1b2");
    let length = nested_tmpdir.as_os_str().len();
    assert!(
        length + 64 <= 107,
        "nested run temporary directory {nested_tmpdir:?} is {length} bytes long and leaves no room for a daemon socket"
    );
    verification.close().await.expect("cleanup");
}

#[tokio::test]
async fn restoring_retained_caches_never_creates_directories_through_their_symlinks() {
    let fixture = tempfile::tempdir().expect("fixture");
    let mut request = sandbox_request(fixture.path(), KernelSupport::NoLandlock).await;
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\nkeep_target = true\n",
    ).expect("retention policy");
    request.policy = *config.verify();
    let retained = fixture.path().join("verify/task/kept");
    std::fs::create_dir_all(retained.parent().expect("task directory")).expect("task directory");
    let outside = fixture.path().join("outside-cache");
    std::fs::create_dir(&outside).expect("outside directory");
    std::os::unix::fs::symlink(&outside, &retained).expect("earlier cache symlink");
    let verification = VerificationCheckout::prepare(request).await.expect("restore");
    assert!(
        !outside.join("target").exists(),
        "preparation must not follow retained cache symlinks"
    );
    verification.close().await.expect("cleanup");
}

fn checked_environment(spec: &ProcessSpec, root: &Path, directory: &Path) -> BTreeMap<&'static str, PathBuf> {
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
            assert!(!path.starts_with(root));
        } else {
            assert!(path.starts_with(directory));
        }
        paths.insert(variable, path.to_path_buf());
    }
    paths
}

#[tokio::test]
async fn checkouts_are_named_after_the_task_of_their_verification_directory() {
    let fixture = tempfile::tempdir().expect("fixture");
    let source = fixture.path().join("source");
    std::fs::create_dir(&source).expect("source");
    git(&source, &["init", "-q"]).await;
    std::fs::write(source.join("README"), "committed").expect("source file");
    git(&source, &["add", "README"]).await;
    git(&source, &["commit", "-qm", "Initial"]).await;
    let head: CommitId = git(&source, &["rev-parse", "HEAD"]).await.parse().expect("head");
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .expect("policy");
    let mut names = Vec::new();
    for task in ["task-a", "task-b"] {
        let request = VerificationRequest {
            directory: absolute(&fixture.path().join("verify").join(task).join("1")),
            source: absolute(&source),
            head: head.clone(),
            policy: *config.verify(),
            test_lock: absolute(&fixture.path().join("test.lock")),
            temporary_root: absolute(fixture.path()),
            support: KernelSupport::NoLandlock,
        };
        let verification = VerificationCheckout::prepare(request).await.expect("prepare");
        let name = verification.checkout().as_path().file_name().expect("checkout name");
        names.push(name.to_str().expect("utf-8 name").to_owned());
        verification.close().await.expect("close");
    }
    assert_eq!(names, ["task-a", "task-b"]);
}

#[tokio::test]
async fn closing_removes_read_only_directories_without_touching_symlink_targets() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir().expect("fixture");
    let mut request = sandbox_request(fixture.path(), KernelSupport::NoLandlock).await;
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .expect("opt-out policy");
    request.policy = *config.verify();
    let outside = fixture.path().join("outside");
    std::fs::create_dir(&outside).expect("outside directory");
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o555)).expect("outside mode");
    let verification = VerificationCheckout::prepare(request).await.expect("prepare");
    let directory = verification.directory().as_path().to_path_buf();
    let temporary = verification.temporary.as_path().to_path_buf();
    // A Go module cache is read-only all the way down; a test may leave the same in its sources or TMPDIR.
    for root in [
        directory.join("go-path/pkg/mod"),
        verification.checkout().as_path().join("left-behind"),
        temporary.join("left-behind"),
    ] {
        let module = root.join("module@v1");
        std::fs::create_dir_all(&module).expect("module directory");
        std::fs::write(module.join("file.go"), "package module").expect("module file");
        std::os::unix::fs::symlink(&outside, module.join("link")).expect("link out of the verification");
        for path in [&module, &root] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).expect("read-only mode");
        }
    }

    verification.close().await.expect("cleanup");

    assert!(!directory.exists());
    assert!(!temporary.exists());
    let mode = std::fs::metadata(&outside)
        .expect("outside survives")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o555);
}

#[tokio::test]
async fn closing_a_kept_build_works_when_the_command_made_the_checkout_read_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir().expect("fixture");
    let mut request = sandbox_request(fixture.path(), KernelSupport::NoLandlock).await;
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\nkeep_target = true\n",
    )
    .expect("kept build policy");
    request.policy = *config.verify();
    let verification = VerificationCheckout::prepare(request).await.expect("prepare");
    let directory = verification.directory().as_path().to_path_buf();
    std::fs::create_dir_all(directory.join("build")).expect("build directory");
    std::fs::write(directory.join("build").join("artifact"), "kept").expect("build artifact");
    // The command removed the write and search bits of the directory that holds the build: moving the build out
    // of it needs them back first.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).expect("read-only directory");

    verification.close().await.expect("cleanup of a kept build");

    assert!(!directory.exists());
}

#[tokio::test]
async fn verification_checks_out_the_captured_commit_when_the_source_has_moved_on() {
    let fixture = tempfile::tempdir().expect("fixture");
    let source = fixture.path().join("source");
    std::fs::create_dir(&source).expect("source directory");
    git(&source, &["init", "-q"]).await;
    std::fs::write(source.join("README"), "judged").expect("judged source");
    git(&source, &["add", "README"]).await;
    git(&source, &["commit", "-qm", "Judged"]).await;
    let head: CommitId = git(&source, &["rev-parse", "HEAD"]).await.parse().expect("commit");
    // A commit made after the gate captured its commit: the gate judges the captured one, never HEAD.
    std::fs::write(source.join("README"), "later").expect("later source");
    git(&source, &["commit", "-qam", "Later"]).await;
    let config = Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .expect("policy");
    let request = VerificationRequest {
        directory: absolute(&fixture.path().join("verify/task/1")),
        source: absolute(&source),
        head,
        policy: *config.verify(),
        test_lock: absolute(&fixture.path().join("test.lock")),
        temporary_root: absolute(fixture.path()),
        support: KernelSupport::NoLandlock,
    };

    let verification = VerificationCheckout::prepare(request).await.expect("prepare");

    assert_eq!(
        std::fs::read_to_string(verification.checkout().as_path().join("README")).expect("checkout source"),
        "judged"
    );
    verification.close().await.expect("cleanup");
}

use std::os::unix::fs::PermissionsExt as _;

use agent_core::config::Verify;

use crate::git::{CommitIdentity, Git};

/// Creates a repository with one commit below `fixture/source` and returns its path and its head.
async fn committed_source(fixture: &Path) -> (PathBuf, CommitId) {
    let source = fixture.join("source");
    std::fs::create_dir(&source).expect("source directory");
    git(&source, &["init", "-q"]).await;
    std::fs::write(source.join("README"), "pinned").expect("tracked source");
    git(&source, &["add", "README"]).await;
    git(&source, &["commit", "-qm", "Initial"]).await;
    let head: CommitId = git(&source, &["rev-parse", "HEAD"]).await.parse().expect("commit");
    (source, head)
}

/// The verification policy of a fixture without sandbox and with the given `keep_target`.
fn unsandboxed_policy(keep_target: bool) -> Verify {
    let config = Config::from_toml_str(&format!(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\nkeep_target = {keep_target}\n"
    ))
    .expect("policy");
    *config.verify()
}

/// Prepares a checkout of `head` in `directory` whose build directory is the shared `warm` one.
async fn prepare_warm(
    fixture: &Path,
    source: &Path,
    head: &CommitId,
    policy: Verify,
    directory: &Path,
    warm: &Path,
) -> VerificationCheckout {
    let request = VerificationRequest {
        directory: absolute(directory),
        source: absolute(source),
        head: head.clone(),
        policy,
        test_lock: absolute(&fixture.join("test.lock")),
        temporary_root: absolute(fixture),
        support: KernelSupport::NoLandlock,
    };
    let git = Git::new(
        absolute(source),
        CommitIdentity::new("Verification".into(), "verification@example.com".into(), None),
    );
    VerificationCheckout::prepare_inner(request, git, None, Some(absolute(warm)))
        .await
        .expect("prepare with warm build")
}

/// The private environment of a checkout, as the commands of its check receive it.
fn environment_of(verification: &VerificationCheckout, fixture: &Path) -> BTreeMap<&'static str, PathBuf> {
    let spec = verification
        .process_spec(
            ProcessSpec {
                program: Program::from_str("/bin/true").expect("program"),
                args: vec![],
                env: BTreeMap::new(),
                working_dir: absolute(fixture),
                stdout_file: fixture.join("stdout"),
                stderr_file: fixture.join("stderr"),
                remove: Vec::new(),
            },
            &absolute(Path::new("/bin")),
        )
        .expect("spec");
    let root = verification
        .directory()
        .as_path()
        .parent()
        .expect("task directory")
        .to_path_buf();
    checked_environment(&spec, &root, verification.directory().as_path())
}

#[tokio::test]
async fn a_warm_build_directory_moves_into_each_checkout_and_back() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    let policy = unsandboxed_policy(false);

    let first = prepare_warm(fixture.path(), &source, &head, policy, &root.join("0"), &warm).await;
    let directory = first.directory().as_path().to_path_buf();
    let paths = environment_of(&first, fixture.path());
    assert_eq!(paths["CARGO_TARGET_DIR"], directory.join("build/target"));
    std::fs::write(paths["CARGO_TARGET_DIR"].join("previous-build"), "build").expect("build marker");
    std::fs::write(paths["CARGO_HOME"].join("previous-download"), "download").expect("download marker");
    first.close().await.expect("cleanup");
    assert!(!directory.exists());
    assert!(warm.join("target/previous-build").exists());
    assert!(warm.join("cargo-home/previous-download").exists());

    let second = prepare_warm(fixture.path(), &source, &head, policy, &root.join("1"), &warm).await;
    let paths = environment_of(&second, fixture.path());
    assert!(paths["CARGO_TARGET_DIR"].join("previous-build").exists());
    assert!(paths["CARGO_HOME"].join("previous-download").exists());
    second.close().await.expect("cleanup");
    assert!(warm.join("target/previous-build").exists());
    assert_eq!(std::fs::read_dir(&root).expect("task directory").count(), 0);
}

#[tokio::test]
async fn a_warm_build_directory_wins_over_keep_target() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    let policy = unsandboxed_policy(true);

    for round in 0..2 {
        let checkout = prepare_warm(
            fixture.path(),
            &source,
            &head,
            policy,
            &root.join(round.to_string()),
            &warm,
        )
        .await;
        let paths = environment_of(&checkout, fixture.path());
        assert_eq!(paths["CARGO_TARGET_DIR"].join("previous-build").exists(), round == 1);
        std::fs::write(paths["CARGO_TARGET_DIR"].join("previous-build"), "build").expect("build marker");
        checkout.close().await.expect("cleanup");
        assert!(!root.join("kept").exists());
        assert!(warm.join("target/previous-build").exists());
    }
}

#[tokio::test]
async fn a_second_checkout_while_the_first_holds_the_warm_build_starts_empty_and_closes_cleanly() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    std::fs::create_dir_all(warm.join("target/first")).expect("warm build");
    std::fs::create_dir_all(warm.join("cargo-home")).expect("warm download cache");
    let policy = unsandboxed_policy(false);

    let first = prepare_warm(fixture.path(), &source, &head, policy, &root.join("a"), &warm).await;
    let first_paths = environment_of(&first, fixture.path());
    assert!(first_paths["CARGO_TARGET_DIR"].join("first").exists());
    let second = prepare_warm(fixture.path(), &source, &head, policy, &root.join("b"), &warm).await;
    let second_paths = environment_of(&second, fixture.path());
    assert!(!second_paths["CARGO_TARGET_DIR"].join("first").exists());
    std::fs::write(second_paths["CARGO_TARGET_DIR"].join("second"), "build").expect("second marker");

    let first_directory = first.directory().as_path().to_path_buf();
    let second_directory = second.directory().as_path().to_path_buf();
    first.close().await.expect("close first");
    second.close().await.expect("close second");
    assert!(warm.join("target/first").exists());
    assert!(!warm.join("target/second").exists());
    assert!(!first_directory.exists());
    assert!(!second_directory.exists());
}

#[tokio::test]
async fn the_first_checkout_to_close_keeps_the_warm_build() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    std::fs::create_dir_all(warm.join("target/first")).expect("warm build");
    std::fs::create_dir_all(warm.join("cargo-home")).expect("warm download cache");
    let policy = unsandboxed_policy(false);

    let first = prepare_warm(fixture.path(), &source, &head, policy, &root.join("a"), &warm).await;
    let second = prepare_warm(fixture.path(), &source, &head, policy, &root.join("b"), &warm).await;
    let second_paths = environment_of(&second, fixture.path());
    std::fs::write(second_paths["CARGO_TARGET_DIR"].join("second"), "build").expect("second marker");

    second.close().await.expect("close second");
    first.close().await.expect("close first");
    assert!(warm.join("target/second").exists());
    assert!(!warm.join("target/first").exists());
}

#[tokio::test]
async fn remove_retained_removes_a_read_only_warm_build_and_accepts_an_absent_one() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    let policy = unsandboxed_policy(false);

    let checkout = prepare_warm(fixture.path(), &source, &head, policy, &root.join("0"), &warm).await;
    let paths = environment_of(&checkout, fixture.path());
    let locked = paths["CARGO_TARGET_DIR"].join("locked");
    std::fs::create_dir(&locked).expect("locked directory");
    std::fs::write(locked.join("file"), "content").expect("locked file");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).expect("read-only directory");
    checkout.close().await.expect("close");
    assert!(warm.join("target/locked/file").exists());

    super::remove_retained(warm.clone()).await.expect("remove warm build");
    assert!(!warm.exists());
    super::remove_retained(warm.clone())
        .await
        .expect("remove absent warm build");
}

#[tokio::test]
async fn a_retired_warm_build_held_by_a_checkout_is_removed_when_the_checkout_closes() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    let policy = unsandboxed_policy(false);

    let checkout = prepare_warm(fixture.path(), &source, &head, policy, &root.join("0"), &warm).await;
    let paths = environment_of(&checkout, fixture.path());
    std::fs::write(paths["CARGO_TARGET_DIR"].join("marker"), "build").expect("marker");
    super::retire_retained(warm.clone())
        .await
        .expect("retire the warm build");
    checkout.close().await.expect("close the checkout that holds the build");
    assert!(!warm.exists());
}

#[tokio::test]
async fn a_reopened_warm_build_survives_the_close_of_its_checkout() {
    let fixture = tempfile::tempdir().expect("fixture");
    let (source, head) = committed_source(fixture.path()).await;
    let root = fixture.path().join("verify/task");
    let warm = fixture.path().join("verify/check-build/task");
    let marker = fixture.path().join("verify/check-build/task.ended");
    let policy = unsandboxed_policy(false);

    let checkout = prepare_warm(fixture.path(), &source, &head, policy, &root.join("0"), &warm).await;
    let paths = environment_of(&checkout, fixture.path());
    std::fs::write(paths["CARGO_TARGET_DIR"].join("marker"), "build").expect("marker");
    super::retire_retained(warm.clone())
        .await
        .expect("retire the warm build");
    assert!(marker.exists());
    super::reopen_retained(warm.clone())
        .await
        .expect("reopen the warm build");
    checkout.close().await.expect("close the checkout");
    assert!(warm.join("target/marker").exists());
    assert!(!marker.exists());
}

#[tokio::test]
async fn remove_retained_also_removes_the_ended_marker_of_the_task() {
    let fixture = tempfile::tempdir().expect("fixture");
    let warm = fixture.path().join("verify/check-build/task");
    let marker = fixture.path().join("verify/check-build/task.ended");

    super::retire_retained(warm.clone())
        .await
        .expect("retire an absent warm build");
    assert!(marker.exists());
    super::remove_retained(warm.clone())
        .await
        .expect("remove the warm build");
    assert!(!marker.exists());
}

#[test]
fn if_present_turns_not_found_into_none_and_keeps_other_errors() {
    let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);

    assert_eq!(super::if_present(Ok(7_u8)).expect("a value is kept"), Some(7));
    assert_eq!(
        super::if_present::<u8>(Err(missing)).expect("NotFound is not a failure"),
        None
    );
    let kind = super::if_present::<u8>(Err(denied))
        .expect_err("a denied path is still a failure")
        .kind();
    assert_eq!(kind, std::io::ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn concurrent_removals_of_one_warm_build_both_succeed() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("temp dir");
    let warm = dir.path().join("check-build").join("task");
    let locked = warm.join("target").join("locked");
    std::fs::create_dir_all(&locked).expect("build directory");
    std::fs::write(locked.join("file"), "built").expect("build file");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).expect("read-only directory");

    // Which of the two calls removes the tree and which finds it gone depends on how they interleave; both must
    // succeed in every interleaving.
    let (first, second) = tokio::join!(
        super::remove_retained(warm.clone()),
        super::remove_retained(warm.clone())
    );

    first.expect("the first removal succeeds");
    second.expect("the second removal succeeds");
    assert!(!warm.exists());
}

#[tokio::test]
async fn restore_owner_access_accepts_an_absent_root() {
    let dir = tempfile::tempdir().expect("temp dir");
    let absent = dir.path().join("check-build").join("task");

    super::restore_owner_access(absent)
        .await
        .expect("a root that is already gone has nothing to restore");
}

#[tokio::test]
async fn remove_tree_accepts_an_absent_path() {
    let dir = tempfile::tempdir().expect("temp dir");
    let absent = dir.path().join("check-build").join("task");

    super::remove_tree(&absent)
        .await
        .expect("a tree that is already gone counts as removed");
}

/// A run inside a gate's checkout under `/tmp` gets `/tmp/<checkout>/tam/<task>` as its TMPDIR. That path plus the
/// 64 bytes a daemon socket needs must stay within the 107-byte socket path limit, or the run cannot start a test daemon.
#[test]
fn a_run_under_the_verification_checkout_has_room_for_a_socket() {
    // `tempfile` adds six random characters to the prefix.
    let checkout = format!("/tmp/{VERIFICATION_TEMP_PREFIX}XXXXXX");
    let tmpdir = format!("{checkout}/tam/task-20261225-234451-ooqp");
    assert!(tmpdir.len() + 64 <= 107, "{tmpdir} is {} bytes", tmpdir.len());
}
