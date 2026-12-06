//! The release table is optional, strict and requires all its fields.

use agent_core::config::{Release, RepoConfig};

const REPO: &str = "base_branch = \"main\"\ngate = [\"make\", \"gate\"]\n";
const RELEASE: &str =
    "[release]\nwhatsnew = \"WhatsNew.md\"\nfragment = \"changes/next.md\"\ntags = [\"agent\", \"agent-core\"]\n";

#[test]
fn release_config_is_absent_by_default_and_parses_when_present() {
    let repo: RepoConfig = toml::from_str(REPO).unwrap();
    assert_eq!(repo.release, None);
    let repo: RepoConfig = toml::from_str(&format!("{REPO}{RELEASE}")).unwrap();
    assert_eq!(
        repo.release,
        Some(Release {
            whatsnew: "WhatsNew.md".parse().unwrap(),
            fragment: "changes/next.md".parse().unwrap(),
            tags: vec!["agent".into(), "agent-core".into()],
        })
    );
}

#[test]
fn release_config_refuses_unknown_keys_missing_fields_and_unsafe_paths() {
    for table in [
        format!("{RELEASE}extra = true\n"),
        RELEASE.replace("whatsnew = \"WhatsNew.md\"\n", ""),
        RELEASE.replace("fragment = \"changes/next.md\"\n", ""),
        RELEASE.replace("tags = [\"agent\", \"agent-core\"]\n", ""),
        RELEASE.replace("WhatsNew.md", "../WhatsNew.md"),
    ] {
        assert!(toml::from_str::<RepoConfig>(&format!("{REPO}{table}")).is_err());
    }
}
