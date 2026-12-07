//! The release issues render their specific correction instructions and configured paths.

use super::*;
use agent_core::config::Language;
use agent_core::fragment::FragmentReason;
use agent_core::repo_path::RepoPath;
use std::path::Path;

#[tokio::test]
async fn release_reasons_render_configured_paths_and_exact_corrections() {
    let texts = ChecksPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let fragment = "notes/pending.md".parse::<RepoPath>().unwrap();
    let issues = [
        (
            Issue::ReleaseFragmentMissing {
                fragment: fragment.clone(),
                whatsnew: "NEWS.md".parse().unwrap(),
            },
            "Write your WhatsNew lines into `notes/pending.md` (headings `### New features`, `### Bug fixes`, `### Enhancements`, `### Configuration`; each line starts with the tags of the crates you changed). The harness raises the versions and writes `NEWS.md` when it merges.",
        ),
        (
            Issue::ReleaseFragmentInvalid {
                fragment: fragment.clone(),
                line: 7,
                reason: FragmentReason::UnknownHeading,
            },
            "Correct `notes/pending.md` at line 7: use one of the four release headings. Use only the four release headings and bullets beginning with known tags in configured order. The harness raises versions and writes the release history when it merges.",
        ),
        (
            Issue::ReleaseFragmentTags {
                fragment,
                missing: vec!["agent-core".into()],
                extra: vec!["agent".into()],
            },
            "Correct the tags in `notes/pending.md`: missing tags: agent-core; extra tags: agent. Together the bullets must name exactly the crates whose code you changed. The harness raises versions and writes the release history when it merges.",
        ),
        (
            Issue::ReleaseFileTouched {
                path: "NEWS.md".parse().unwrap(),
            },
            "Restore the harness-owned release edits in `NEWS.md`. Leave crate and workspace-package version lines and the release history to the harness. Write your WhatsNew lines into the configured release fragment instead; the harness raises versions and writes the release history when it merges.",
        ),
    ];
    for (issue, expected) in issues {
        assert_eq!(reason(&texts, &issue).unwrap(), expected);
    }
}

#[tokio::test]
async fn an_empty_side_of_the_tag_difference_is_rendered_as_none() {
    let texts = ChecksPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let issue = Issue::ReleaseFragmentTags {
        fragment: "notes/pending.md".parse().unwrap(),
        missing: vec!["agent-core".into()],
        extra: vec![],
    };

    assert_eq!(
        reason(&texts, &issue).unwrap(),
        "Correct the tags in `notes/pending.md`: missing tags: agent-core; extra tags: none. Together the bullets must name exactly the crates whose code you changed. The harness raises versions and writes the release history when it merges."
    );
}

#[tokio::test]
async fn a_fragment_without_crate_code_is_told_to_be_removed() {
    let texts = ChecksPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let issue = Issue::ReleaseFragmentWithoutCode {
        fragment: "notes/pending.md".parse().unwrap(),
    };

    assert_eq!(
        reason(&texts, &issue).unwrap(),
        "This branch changes the code of no versioned crate, so it has no release: remove `notes/pending.md` (`git rm notes/pending.md`) and commit. The harness merges it without raising a version or writing the release history."
    );
}
