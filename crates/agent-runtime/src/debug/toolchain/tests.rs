//! Toolchain diagnostics with a deterministic fake rustup.
use super::*;
use std::os::unix::fs::PermissionsExt;

fn fixture(script: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temporary repository");
    let program = dir.path().join("rustup");
    std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).expect("fake rustup");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).expect("executable");
    (dir, program)
}

#[tokio::test]
async fn toolchain_diagnostic_reports_requested_channel_and_installation() {
    let (dir, program) = fixture(
        "case \"$*\" in 'toolchain list') printf 'stable-x86_64-unknown-linux-gnu (default)\\n1.99.1-x86_64-unknown-linux-gnu\\nnightly-2026-12-01-x86_64-unknown-linux-gnu\\n' ;; show) printf 'Default host: x86_64-unknown-linux-gnu\\n' ;; *) exit 2 ;; esac",
    );
    for (channel, installed) in [
        ("1.99.1", true),
        ("stable", true),
        ("1.99", false),
        ("nightly", false),
        ("stable-x86_64-unknown-linux-gnu", true),
    ] {
        std::fs::write(
            dir.path().join("rust-toolchain.toml"),
            format!("[toolchain]\nchannel = '{channel}'\ncomponents = ['clippy']\n"),
        )
        .expect("config");
        assert_eq!(
            describe(dir.path(), &program).await.expect("diagnostic"),
            Some(format!("Rust toolchain: {channel}; installed: {installed}"))
        );
    }
}

#[tokio::test]
async fn toolchain_diagnostic_skips_repositories_without_a_toolchain_file() {
    let dir = tempfile::tempdir().expect("repository");
    assert_eq!(
        describe(dir.path(), &dir.path().join("missing-rustup"))
            .await
            .expect("no toolchain"),
        None
    );
}

#[tokio::test]
async fn toolchain_diagnostic_reports_invalid_configuration_and_failed_listing() {
    let (dir, program) = fixture("exit 3");
    let path = dir.path().join("rust-toolchain.toml");
    for invalid in ["not TOML", "[toolchain]", "[toolchain]\nchannel = 1"] {
        std::fs::write(&path, invalid).expect("invalid config");
        assert!(matches!(
            describe(dir.path(), &program).await,
            Err(ToolchainError::Parse(_))
        ));
    }
    std::fs::write(&path, "[toolchain]\nchannel = 'nightly'").expect("config");
    assert!(matches!(
        describe(dir.path(), &program).await,
        Err(ToolchainError::Listing {
            exit: crate::process::ExitReport::Exited { code: 3 }
        })
    ));
    assert!(matches!(
        describe(dir.path(), &dir.path().join("missing")).await,
        Err(ToolchainError::Capture(_))
    ));
}

#[tokio::test]
async fn toolchain_diagnostic_bounds_files_and_listing_and_rejects_non_text() {
    let (dir, program) = fixture("head -c 70000 /dev/zero");
    let path = dir.path().join("rust-toolchain.toml");
    std::fs::write(&path, " ".repeat(70000)).expect("large config");
    assert!(matches!(
        describe(dir.path(), &program).await,
        Err(ToolchainError::Read(crate::text_file::TextFileError::TooLarge { .. }))
    ));
    std::fs::write(&path, "[toolchain]\nchannel = 'nightly'").expect("config");
    assert!(matches!(
        describe(dir.path(), &program).await,
        Err(ToolchainError::TooLarge)
    ));
    std::fs::write(&program, "#!/bin/sh\nprintf '\\377'\n").expect("non-text listing");
    assert!(matches!(
        describe(dir.path(), &program).await,
        Err(ToolchainError::Utf8(_))
    ));
}

#[tokio::test]
async fn review_symlinked_toolchain_is_refused_without_reading_its_target() {
    let (dir, program) = fixture("exit 2");
    let target = dir.path().join("private");
    std::fs::write(&target, "private-sentinel-not-a-toolchain").expect("private file");
    std::os::unix::fs::symlink(&target, dir.path().join("rust-toolchain.toml")).expect("toolchain alias");

    let error = describe(dir.path(), &program).await.expect_err("symlink refused");

    assert!(matches!(error, ToolchainError::Read(_)));
    assert!(!crate::process::error_chain(&error).contains("private-sentinel-not-a-toolchain"));
}
