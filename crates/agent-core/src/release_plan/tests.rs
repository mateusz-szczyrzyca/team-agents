//! The release of a pull request: the new texts of the files from their old texts.

use super::*;
use crate::fragment::parse_fragment;

/// The tags of the repository's release table.
fn tags() -> Vec<String> {
    ["agent", "agent-core", "agent-runtime"].map(str::to_owned).to_vec()
}

/// A version `0.minor.0`.
const fn version(minor: u64) -> CrateVersion {
    CrateVersion {
        major: 0,
        minor,
        patch: 0,
    }
}

/// A crate `tag` in `crates/<tag>` at the base version `0.minor.0` whose manifest says so.
fn crate_at(tag: &str, minor: u64) -> ReleaseCrate {
    ReleaseCrate {
        dir: RepoPath::try_from(format!("crates/{tag}")).expect("a repository path"),
        tag: tag.to_owned(),
        base: version(minor),
        manifest: format!(
            "[package]\nname = \"{tag}\"\n# the version\nversion = \"0.{minor}.0\"\nedition = \"2024\"\n"
        ),
    }
}

/// A `Cargo.lock` with the workspace crates `agent` and `agent-core` and a registry package of the same name as the
/// second.
const LOCK: &str = r#"version = 4

[[package]]
name = "agent"
version = "0.224.0"
dependencies = [
 "agent-core",
]

[[package]]
name = "agent-core"
version = "0.222.0"

[[package]]
name = "agent-core"
version = "9.9.9"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "abc"
"#;

/// The head of a `WhatsNew` file.
const WHATSNEW: &str =
    "# What is new\n\nIntro.\n\n## agent 0.224.0 — 01.12.2026 — PR #1\n\n### Bug fixes\n- [agent] Old.\n";

/// The inputs of the pull request #7 that changed `agent` and `agent-core`.
fn edits_of(crates: &[ReleaseCrate], lock: &str) -> Result<ReleaseEdits, ReleaseError> {
    let fragment = parse_fragment("### Enhancements\n- [agent] [agent-core] Better.\n", &tags()).expect("a fragment");
    plan_release(&ReleaseInput {
        crates,
        lock,
        whatsnew: WHATSNEW,
        fragment: &fragment,
        tags: &tags(),
        date: Date::from_calendar_date(2026, time::Month::December, 6).expect("a date"),
        pr: PrNumber::new(std::num::NonZeroU32::new(7).expect("a pull request number")),
    })
}

#[test]
fn the_versions_of_the_changed_crates_are_raised_by_one_minor_in_manifests_and_lock() {
    let crates = [crate_at("agent", 224), crate_at("agent-core", 222)];

    let edits = edits_of(&crates, LOCK).expect("a release");

    assert_eq!(
        edits.manifests,
        [
            (
                crates[0].dir.clone(),
                "[package]\nname = \"agent\"\n# the version\nversion = \"0.225.0\"\nedition = \"2024\"\n".to_owned()
            ),
            (
                crates[1].dir.clone(),
                "[package]\nname = \"agent-core\"\n# the version\nversion = \"0.223.0\"\nedition = \"2024\"\n"
                    .to_owned()
            ),
        ]
    );
    assert_eq!(
        edits.lock,
        LOCK.replace("version = \"0.224.0\"", "version = \"0.225.0\"")
            .replace("version = \"0.222.0\"", "version = \"0.223.0\"")
    );
}

#[test]
fn the_entry_of_the_pull_request_is_written_at_the_top_of_the_whatsnew_file() {
    let crates = [crate_at("agent", 224), crate_at("agent-core", 222)];

    let edits = edits_of(&crates, LOCK).expect("a release");

    assert_eq!(
        edits.whatsnew,
        "# What is new\n\nIntro.\n\n## agent 0.225.0 · agent-core 0.223.0 — 06.12.2026 — PR #7\n\n### Enhancements\n- [agent] [agent-core] Better.\n\n## agent 0.224.0 — 01.12.2026 — PR #1\n\n### Bug fixes\n- [agent] Old.\n"
    );
}

#[test]
fn the_raised_crates_are_listed_with_their_old_and_new_versions() {
    let crates = [crate_at("agent", 224), crate_at("agent-core", 222)];

    let edits = edits_of(&crates, LOCK).expect("a release");

    assert_eq!(
        edits.raised,
        [
            RaisedCrate {
                name: "agent".to_owned(),
                old: version(224),
                new: version(225)
            },
            RaisedCrate {
                name: "agent-core".to_owned(),
                old: version(222),
                new: version(223)
            },
        ]
    );
}

#[test]
fn a_lock_that_does_not_hold_the_base_version_is_refused() {
    let crates = [crate_at("agent", 230)];

    let error = edits_of(&crates, LOCK).expect_err("the lock has another version");

    assert!(matches!(error, ReleaseError::LockVersionMismatch { ref crate_name, .. } if crate_name == "agent"));
}

#[test]
fn a_manifest_without_a_version_is_refused() {
    let mut broken = crate_at("agent", 224);
    broken.manifest = "[package]\nname = \"agent\"\n".to_owned();

    let error = edits_of(&[broken], LOCK).expect_err("no version to raise");

    assert_eq!(error, ReleaseError::MissingManifestVersion);
}
