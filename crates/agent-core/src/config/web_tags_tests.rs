//! `[web] allowed_tags`: the Tailscale tags whose devices may answer on the dashboard.

use super::{Config, TailscaleTag};

#[test]
fn allowed_tags_are_read_in_lowercase() {
    let config = Config::from_toml_str("[web]\nallowed_tags = [\"tag:Trusted\", \"tag:to-limited\"]\n").unwrap();

    let tags: Vec<_> = config.web().allowed_tags.iter().map(TailscaleTag::as_str).collect();

    assert_eq!(tags, ["tag:trusted", "tag:to-limited"]);
}

#[test]
fn allowed_tags_default_to_none() {
    let config = Config::from_toml_str("[web]\nallowed_logins = [\"you@example.com\"]\n").unwrap();

    assert_eq!(config.web().allowed_tags, Vec::<TailscaleTag>::new());
}

#[test]
fn a_tag_without_its_prefix_is_refused() {
    for text in ["trusted", "tag:", "tag:a:b", "tag:with space"] {
        let error = Config::from_toml_str(&format!("[web]\nallowed_tags = [\"{text}\"]\n")).unwrap_err();

        assert!(format!("{error:?}").contains("Tailscale tag"), "{text}: {error:?}");
    }
}
