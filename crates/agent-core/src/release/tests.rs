use super::*;

/// Copy of this repository's `crates/agent/Cargo.toml` at baseline.
const REAL_AGENT_MANIFEST: &str = r#"[package]
name = "agent"
description = "The agent command: CLI commands and the daemon"
version = "0.246.0"
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish.workspace = true

[dependencies]
agent-core.workspace = true
agent-runtime.workspace = true
agent-web.workspace = true
clap.workspace = true
# The daemon watches the questions files for the human's saves: inotify only, without the default features.
notify.workspace = true
# The daemon draws its IDs from the operating system's entropy: `sys_rng` and `std_rng` give `StdRng::try_from_rng`.
rand = { workspace = true, features = ["std", "std_rng", "sys_rng"] }
# `process` for the user ID of the daemon, which names the runtime directory of its session, and for the SIGTERM the tests
# send to a daemon they started.
rustix.workspace = true
serde_json.workspace = true
thiserror.workspace = true
# `local-offset`: a reset time without a zone in a provider's message is read in the machine's time zone.
time = { workspace = true, features = ["local-offset"] }
# `net` for the daemon's Unix socket and its client, `signal` for SIGTERM and SIGINT, `rt` and `time` come from the workspace.
tokio = { workspace = true, features = ["net", "signal"] }
tokio-util.workspace = true
tracing.workspace = true
tracing-subscriber.workspace = true

[dev-dependencies]
rusqlite.workspace = true
tempfile.workspace = true
# `test-util` for the paused clock of the timeout tests.
tokio = { workspace = true, features = ["net", "signal", "test-util"] }

[lints]
workspace = true
"#;

const fn ver(major: u64, minor: u64, patch: u64) -> CrateVersion {
    CrateVersion { major, minor, patch }
}

#[test]
fn raise_manifest_replaces_only_package_version_in_real_agent_manifest() {
    let updated = raise_manifest(REAL_AGENT_MANIFEST, ver(0, 247, 0)).expect("raise real manifest");
    let expected = REAL_AGENT_MANIFEST.replacen(r#"version = "0.246.0""#, r#"version = "0.247.0""#, 1);
    assert_eq!(updated, expected);
}

#[test]
fn raise_manifest_preserves_inline_comment_spacing_and_crlf() {
    let manifest = "[package]\r\nname = \"demo\"\r\n  version  =  \"1.2.3\"  # keep me\r\n";
    let updated = raise_manifest(manifest, ver(1, 3, 0)).expect("raise crlf manifest");
    assert_eq!(
        updated,
        "[package]\r\nname = \"demo\"\r\n  version  =  \"1.3.0\"  # keep me\r\n"
    );
}

#[test]
fn raise_manifest_ignores_version_lines_outside_package_table() {
    let manifest = "\
[workspace.package]
version = \"9.9.9\"

[package]
name = \"demo\"
version = \"0.1.0\"

[package.metadata]
version = \"8.8.8\"

[dependencies]
foo = { version = \"1.0.0\" }
";
    let expected = "\
[workspace.package]
version = \"9.9.9\"

[package]
name = \"demo\"
version = \"0.2.0\"

[package.metadata]
version = \"8.8.8\"

[dependencies]
foo = { version = \"1.0.0\" }
";
    let updated = raise_manifest(manifest, ver(0, 2, 0)).expect("raise package version only");
    assert_eq!(updated, expected);
}

#[test]
fn raise_manifest_rejects_missing_package_or_missing_version() {
    let no_package = "[workspace]\nmembers = [\"crates/a\"]\n";
    assert_eq!(
        raise_manifest(no_package, ver(0, 1, 0)),
        Err(ReleaseError::MissingManifestVersion)
    );

    let inherited = "[package]\nname = \"demo\"\nversion.workspace = true\n";
    assert_eq!(
        raise_manifest(inherited, ver(0, 1, 0)),
        Err(ReleaseError::MissingManifestVersion)
    );
}

#[test]
fn raise_manifest_rejects_non_semver_or_table_version() {
    let table_version = "[package]\nname = \"demo\"\nversion = { workspace = true }\n";
    assert_eq!(
        raise_manifest(table_version, ver(0, 1, 0)),
        Err(ReleaseError::InvalidManifestVersion {
            found: "{ workspace = true }".to_owned(),
        })
    );

    let bad_semver = "[package]\nname = \"demo\"\nversion = \"1.2\"\n";
    assert_eq!(
        raise_manifest(bad_semver, ver(0, 1, 0)),
        Err(ReleaseError::InvalidManifestVersion {
            found: "\"1.2\"".to_owned(),
        })
    );
}

#[test]
fn raise_manifest_rejects_duplicate_package_version() {
    let dup = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nversion = \"0.2.0\"\n";
    assert_eq!(
        raise_manifest(dup, ver(0, 3, 0)),
        Err(ReleaseError::DuplicateManifestVersion)
    );
}

#[test]
fn raise_manifest_preserves_non_ascii_comments_and_description() {
    let manifest = "# Komentarz: żółć — 日本語\n[package]\nname = \"demo\"\ndescription = \"Narzędzie — ツール\"\nversion = \"0.4.0\" # wersja\n";
    let updated = raise_manifest(manifest, ver(0, 5, 0)).expect("raise non-ascii manifest");
    assert_eq!(
        updated,
        "# Komentarz: żółć — 日本語\n[package]\nname = \"demo\"\ndescription = \"Narzędzie — ツール\"\nversion = \"0.5.0\" # wersja\n"
    );
}

/// Real excerpt of this repository's `Cargo.lock` with added registry packages matching workspace crate names.
const REAL_LOCK_EXCERPT: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = "agent"
version = "0.246.0"
dependencies = [
 "agent-core",
 "agent-runtime",
 "agent-web",
 "clap",
 "notify",
 "rand",
 "rusqlite",
 "rustix",
 "serde_json",
 "tempfile",
 "thiserror",
 "time",
 "tokio",
 "tokio-util",
 "tracing",
 "tracing-subscriber",
]

[[package]]
name = "agent"
version = "0.246.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000001"

[[package]]
name = "agent-core"
version = "0.222.0"
dependencies = [
 "rand",
 "serde",
 "serde_json",
 "strum",
 "thiserror",
 "time",
 "toml",
]

[[package]]
name = "agent-runtime"
version = "0.181.0"
dependencies = [
 "agent-core",
 "rand",
 "reqwest",
 "rusqlite",
 "rustix",
 "serde",
 "serde_json",
 "strum",
 "tempfile",
 "thiserror",
 "time",
 "tokio",
 "tokio-util",
 "tracing",
 "tracing-subscriber",
]

[[package]]
name = "agent-runtime"
version = "0.181.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000002"

[[package]]
name = "agent-web"
version = "0.136.0"
dependencies = [
 "agent-core",
 "agent-runtime",
 "axum",
 "clap",
 "notify",
 "reqwest",
 "rustix",
 "serde_json",
 "tempfile",
 "thiserror",
 "time",
 "tokio",
 "tokio-util",
 "tracing",
 "tracing-subscriber",
]

[[package]]
name = "anstyle"
version = "1.0.14"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "940b3a0ca603d1eade50a4846a2afffd5ef57a9feac2c0e2ec2e14f9ead76000"
"#;

fn bump(name: &str, old: CrateVersion, new: CrateVersion) -> RaisedCrate {
    RaisedCrate {
        name: name.to_owned(),
        old,
        new,
    }
}

#[test]
fn raise_lock_updates_workspace_crates_and_leaves_registry_package_unchanged() {
    let crates = [
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
        bump("agent-runtime", ver(0, 181, 0), ver(0, 182, 0)),
    ];
    let updated = raise_lock(REAL_LOCK_EXCERPT, &crates).expect("raise workspace crates in lock");
    let expected = REAL_LOCK_EXCERPT
        .replacen(
            "name = \"agent\"\nversion = \"0.246.0\"\ndependencies",
            "name = \"agent\"\nversion = \"0.247.0\"\ndependencies",
            1,
        )
        .replacen(
            "name = \"agent-runtime\"\nversion = \"0.181.0\"\ndependencies",
            "name = \"agent-runtime\"\nversion = \"0.182.0\"\ndependencies",
            1,
        );
    assert_eq!(updated, expected);
}

#[test]
fn raise_lock_with_empty_crates_returns_input_unchanged() {
    let updated = raise_lock(REAL_LOCK_EXCERPT, &[]).expect("empty raises keep lock unchanged");
    assert_eq!(updated, REAL_LOCK_EXCERPT);
}

#[test]
fn raise_lock_rejects_missing_workspace_crate() {
    let missing = [bump("agent-missing", ver(0, 1, 0), ver(0, 2, 0))];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &missing),
        Err(ReleaseError::MissingLockPackage {
            crate_name: "agent-missing".to_owned(),
        })
    );

    // `anstyle` exists only as a registry package (with `source =`), never as a workspace crate.
    let registry_only = [bump("anstyle", ver(1, 0, 14), ver(1, 1, 0))];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &registry_only),
        Err(ReleaseError::MissingLockPackage {
            crate_name: "anstyle".to_owned(),
        })
    );
}

#[test]
fn raise_lock_rejects_mismatched_old_version() {
    let wrong_old = [bump("agent", ver(0, 245, 0), ver(0, 246, 0))];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &wrong_old),
        Err(ReleaseError::LockVersionMismatch {
            crate_name: "agent".to_owned(),
            expected: ver(0, 245, 0),
            found: ver(0, 246, 0),
        })
    );
}

#[test]
fn raise_lock_rejects_duplicate_crate_request_or_duplicate_workspace_stanza() {
    let dup_request = [
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
    ];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &dup_request),
        Err(ReleaseError::DuplicateLockPackage {
            crate_name: "agent".to_owned(),
        })
    );

    let dup_stanza = "\
[[package]]
name = \"agent\"
version = \"0.246.0\"

[[package]]
name = \"agent\"
version = \"0.246.0\"
";
    assert_eq!(
        raise_lock(dup_stanza, &[bump("agent", ver(0, 246, 0), ver(0, 247, 0))]),
        Err(ReleaseError::DuplicateLockPackage {
            crate_name: "agent".to_owned(),
        })
    );
}

#[test]
fn raise_lock_rejects_missing_or_invalid_version_in_workspace_stanza() {
    let no_version = "[[package]]\nname = \"agent\"\n";
    assert_eq!(
        raise_lock(no_version, &[bump("agent", ver(0, 1, 0), ver(0, 2, 0))]),
        Err(ReleaseError::InvalidLockVersion {
            crate_name: "agent".to_owned(),
            found: String::new(),
        })
    );

    let bad_version = "[[package]]\nname = \"agent\"\nversion = \"not-semver\"\n";
    assert_eq!(
        raise_lock(bad_version, &[bump("agent", ver(0, 1, 0), ver(0, 2, 0))]),
        Err(ReleaseError::InvalidLockVersion {
            crate_name: "agent".to_owned(),
            found: "\"not-semver\"".to_owned(),
        })
    );
}
