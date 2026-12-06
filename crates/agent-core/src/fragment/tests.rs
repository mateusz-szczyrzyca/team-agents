use super::*;

fn tags() -> Vec<String> {
    ["agent", "agent-core", "agent-runtime", "agentbus"]
        .map(str::to_owned)
        .to_vec()
}

#[test]
fn parses_valid_fragment_in_standard_section_order() {
    let found = parse_fragment("### Configuration\n- [agent-core] new: `release` — réglage.\n\n### New features\n- [agent] [agent-core] Publish notes.\n", &tags()).unwrap();
    assert_eq!(
        found.sections(),
        &[
            (
                Heading::NewFeatures,
                vec![FragmentLine {
                    tags: vec!["agent".into(), "agent-core".into()],
                    text: "Publish notes.".into()
                }]
            ),
            (
                Heading::Configuration,
                vec![FragmentLine {
                    tags: vec!["agent-core".into()],
                    text: "new: `release` — réglage.".into()
                }]
            ),
        ]
    );
    assert_eq!(found.tags(), BTreeSet::from(["agent".into(), "agent-core".into()]));
}

#[test]
fn rejects_malformed_fragments_at_the_first_invalid_line() {
    for (text, line, reason) in [
        ("### Other\n", 1, FragmentReason::UnknownHeading),
        ("### Bug fixes\n### Bug fixes\n", 2, FragmentReason::DuplicateHeading),
        ("### Enhancements\n- Missing tag\n", 2, FragmentReason::InvalidBullet),
        (
            "### Enhancements\n- [agent-core] [agent] Wrong order\n",
            2,
            FragmentReason::TagOrder,
        ),
        (
            "### Enhancements\n- [agent] [agent] Repeated\n",
            2,
            FragmentReason::TagOrder,
        ),
        (
            "### Enhancements\n- [other] Unknown\n",
            2,
            FragmentReason::UnknownTag { tag: "other".into() },
        ),
        ("Intro\n### Bug fixes\n", 1, FragmentReason::BeforeHeading),
        ("### Bug fixes\n- [agent]\n", 2, FragmentReason::InvalidBullet),
    ] {
        assert_eq!(
            parse_fragment(text, &tags()),
            Err(FragmentError::Invalid { line, reason }),
            "{text}"
        );
    }
}

#[test]
fn empty_fragment_has_no_sections_or_tags() {
    let found = parse_fragment("\n", &tags()).unwrap();
    assert_eq!(found.sections(), &[]);
    assert_eq!(found.tags(), BTreeSet::new());
}
