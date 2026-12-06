//! Release policy selection and git collection against an isolated repository.

use super::*;
use agent_core::repo_path::PathPattern;
use agent_runtime::git::{CommitIdentity, Revision};
use std::path::Path;
use std::process::Command;

fn settings() -> Release {
    Release {
        whatsnew: "WhatsNew.md".parse().unwrap(),
        fragment: "changes/next.md".parse().unwrap(),
        tags: vec!["agent-core".into()],
    }
}
fn raw(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8(output.stderr).unwrap()
    );
}
fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn release_inputs_policy_keeps_integration_and_unconfigured_repositories_legacy() {
    let settings = settings();
    assert_eq!(policy(None, PublicationMode::PerItem), None);
    assert_eq!(policy(Some(&settings), PublicationMode::Integration), None);
    assert_eq!(policy(Some(&settings), PublicationMode::PerItem), Some(&settings));
}

#[tokio::test]
async fn release_inputs_read_both_sides_and_include_untouched_workspace_crates() {
    let dir = tempfile::tempdir().unwrap();
    raw(dir.path(), &["init", "-b", "main"]);
    let manifest = "[package]\nname = \"agent-core\"\nversion = \"0.10.0\"\n";
    write(dir.path(), "crates/agent-core/Cargo.toml", manifest);
    write(
        dir.path(),
        "crates/other/Cargo.toml",
        &manifest.replace("agent-core", "other"),
    );
    write(
        dir.path(),
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"agent-core\"\nversion = \"0.10.0\"\n",
    );
    raw(dir.path(), &["add", "."]);
    raw(dir.path(), &["commit", "-m", "base"]);
    let git = Git::new(
        dir.path().to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Test".into(), "test@example.com".into(), None),
    )
    .without_ambient_config();
    let base = git.rev_parse(&Revision::Head).await.unwrap();
    let notes = "### Enhancements\n- [agent-core] Handles café.\n";
    write(dir.path(), "changes/next.md", notes);
    write(
        dir.path(),
        "crates/agent-core/Cargo.toml",
        &manifest.replace("0.10.0", "0.11.0"),
    );
    raw(dir.path(), &["add", "."]);
    raw(dir.path(), &["commit", "-m", "round"]);
    let head = git.rev_parse(&Revision::Head).await.unwrap();
    let files = git.range_changes(&base, &head).await.unwrap();
    let patterns = vec!["crates/*".parse::<PathPattern>().unwrap()].try_into().unwrap();
    let (dirs, texts) = inputs(&git, &base, &head, &settings(), &files, &patterns)
        .await
        .unwrap();
    assert_eq!(
        dirs,
        vec!["crates/agent-core".parse().unwrap(), "crates/other".parse().unwrap()]
    );
    assert_eq!(
        texts,
        vec![
            ReleaseText {
                path: "changes/next.md".parse().unwrap(),
                base: String::new(),
                head: notes.into()
            },
            ReleaseText {
                path: "crates/agent-core/Cargo.toml".parse().unwrap(),
                base: manifest.into(),
                head: manifest.replace("0.10.0", "0.11.0")
            }
        ]
    );
}

#[tokio::test]
async fn release_inputs_preserve_fragment_text_when_only_its_mode_changes() {
    let dir = tempfile::tempdir().unwrap();
    raw(dir.path(), &["init", "-b", "main"]);
    let notes = "### Enhancements\n- [agent-core] Handles café.";
    write(dir.path(), "changes/next.md", notes);
    raw(dir.path(), &["add", "."]);
    raw(dir.path(), &["commit", "-m", "base"]);
    let git = Git::new(
        dir.path().to_str().unwrap().parse().unwrap(),
        CommitIdentity::new("Test".into(), "test@example.com".into(), None),
    )
    .without_ambient_config();
    let base = git.rev_parse(&Revision::Head).await.unwrap();
    raw(dir.path(), &["update-index", "--chmod=+x", "changes/next.md"]);
    raw(dir.path(), &["commit", "-m", "mode"]);
    let head = git.rev_parse(&Revision::Head).await.unwrap();
    let files = git.range_changes(&base, &head).await.unwrap();
    let (_, texts) = inputs(&git, &base, &head, &settings(), &files, &PathPatterns::default())
        .await
        .unwrap();
    assert_eq!(
        texts,
        vec![ReleaseText {
            path: "changes/next.md".parse().unwrap(),
            base: notes.into(),
            head: notes.into(),
        }]
    );
}
