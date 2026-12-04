use super::*;

/// The names of the sections, in order.
fn names(found: &[Section]) -> Vec<&str> {
    found.iter().map(|section| section.name.as_str()).collect()
}

#[test]
fn estimated_tokens_rounds_up_by_four_characters() {
    assert_eq!(estimated_tokens(0), 0);
    assert_eq!(estimated_tokens(1), 1);
    assert_eq!(estimated_tokens(4), 1);
    assert_eq!(estimated_tokens(5), 2);
    assert_eq!(estimated_tokens(146_350), 36_588);
}

#[test]
fn sections_split_at_headings_and_count_their_characters() {
    let found = sections("intro\n# A\nab\n## B (pull request #5)\nxyz\n");

    assert_eq!(
        found,
        vec![
            Section {
                name: SectionName("(before the first heading)".to_owned()),
                chars: 6
            },
            Section {
                name: SectionName("A".to_owned()),
                chars: 7
            },
            Section {
                name: SectionName("B".to_owned()),
                chars: 27
            },
        ]
    );
    assert_eq!(found.iter().map(|section| section.chars).sum::<u64>(), 40);
    assert_eq!(sections(""), Vec::new());
}

#[test]
fn headings_inside_a_fenced_block_and_level_three_are_not_sections() {
    let prompt = "# Top\n```\n## Inside\n```\n### Deeper\nend\n";

    let found = sections(prompt);

    assert_eq!(found.len(), 1);
    assert_eq!(names(&found), vec!["Top"]);
    assert_eq!(found[0].chars, 39);
}

#[test]
fn heading_names_are_cut_before_parenthesis_and_colon() {
    let prompt = "## Your item: 7.2 — Each question\n# THE REVIEWERS ASKED FOR CHANGES (pull request #539, fix pass 1 of 5)\n## 7. Errors — `ERR`\n";

    let found = sections(prompt);

    assert_eq!(
        names(&found),
        vec!["Your item", "THE REVIEWERS ASKED FOR CHANGES", "7. Errors — `ERR`"]
    );
}

#[test]
fn a_heading_with_no_name_is_untitled() {
    assert_eq!(
        sections("# \nbody\n"),
        vec![Section {
            name: SectionName("(untitled)".to_owned()),
            chars: 8
        }]
    );
}

#[test]
fn a_repeated_name_is_one_section_with_summed_characters() {
    let found = sections("# A\nab\n# B\nc\n# A\nxyz\n");

    assert_eq!(
        found,
        vec![
            Section {
                name: SectionName("A".to_owned()),
                chars: 15
            },
            Section {
                name: SectionName("B".to_owned()),
                chars: 6
            },
        ]
    );
}

#[test]
fn characters_are_counted_not_bytes() {
    assert_eq!(
        sections("żółw\n"),
        vec![Section {
            name: SectionName("(before the first heading)".to_owned()),
            chars: 5
        }]
    );
}

#[test]
fn day_stats_aggregate_runs_per_role() {
    let mut day = DayStats::default();
    day.add(Role::Coordinator, CliKind::Claude, &"a".repeat(100));
    day.add(Role::Coordinator, CliKind::Claude, &"a".repeat(300));
    day.add(Role::Member, CliKind::Claude, &"a".repeat(50));

    let coordinator = day.role(Role::Coordinator);
    assert_eq!(
        (coordinator.runs(), coordinator.chars(), coordinator.longest()),
        (2, 400, 300)
    );
    assert_eq!(day.role(Role::Member).runs(), 1);
    assert_eq!(day.role(Role::Worker), Totals::default());
}

#[test]
fn day_stats_aggregate_runs_per_cli_kind() {
    let mut day = DayStats::default();
    day.add(Role::Member, CliKind::Codex, &"a".repeat(10));
    day.add(Role::Member, CliKind::Codex, &"a".repeat(30));

    let codex = day.cli(CliKind::Codex);
    assert_eq!((codex.runs(), codex.chars(), codex.longest()), (2, 40, 30));
    assert_eq!(day.cli(CliKind::Claude), Totals::default());
}

#[test]
fn day_stats_count_a_section_once_per_run_with_its_characters() {
    let mut day = DayStats::default();
    day.add(Role::Solo, CliKind::Claude, "# A\nab\n# B\nc\n# A\nxyz\n");
    day.add(Role::Solo, CliKind::Claude, "# A\nq\n");

    let a = day.section("A");
    assert_eq!((a.runs(), a.chars(), a.longest()), (2, 21, 15));
    let b = day.section("B");
    assert_eq!((b.runs(), b.chars(), b.longest()), (1, 6, 6));
    assert_eq!(day.section("C"), Totals::default());
}

#[test]
fn merge_equals_adding_the_runs_of_both() {
    let first = "# Plan\nstep one\n";
    let second = "# Plan\nstep two is longer\n";
    let third = "intro only\n";

    let mut one = DayStats::default();
    one.add(Role::Coordinator, CliKind::Claude, first);

    let mut two = DayStats::default();
    two.add(Role::Coordinator, CliKind::Claude, second);
    two.add(Role::Member, CliKind::Codex, third);

    let mut all = DayStats::default();
    all.add(Role::Coordinator, CliKind::Claude, first);
    all.add(Role::Coordinator, CliKind::Claude, second);
    all.add(Role::Member, CliKind::Codex, third);
    assert_eq!(all.role(Role::Coordinator).runs(), 2);

    one.merge(&two);

    assert_eq!(one, all);
}

#[test]
fn a_heading_after_a_closed_fence_starts_a_section() {
    let prompt = "# Top\n```\n## Inside\n```\n## After\nxy\n";

    let found = sections(prompt);

    assert_eq!(
        found,
        vec![
            Section {
                name: SectionName("Top".to_owned()),
                chars: 24,
            },
            Section {
                name: SectionName("After".to_owned()),
                chars: 12,
            },
        ]
    );
}

#[test]
fn day_stats_list_every_section_with_its_totals_in_name_order() {
    let mut stats = DayStats::default();
    stats.add(Role::Coordinator, CliKind::Claude, "# B\nxx\n# A\ny\n");
    stats.add(Role::Member, CliKind::Codex, "# A\nzz\n");

    let listed: Vec<_> = stats
        .section_totals()
        .map(|(name, totals)| (name.as_str().to_owned(), totals))
        .collect();

    assert_eq!(
        listed,
        vec![
            (
                "A".to_owned(),
                Totals {
                    runs: 2,
                    chars: 13,
                    longest: 7,
                },
            ),
            (
                "B".to_owned(),
                Totals {
                    runs: 1,
                    chars: 7,
                    longest: 7,
                },
            ),
        ]
    );
}

#[test]
fn day_stats_count_the_runs_holding_any_of_some_sections_once_each() {
    let mut one = DayStats::default();
    one.add(Role::Coordinator, CliKind::Claude, "# A\nx\n# B\ny\n");
    one.add(Role::Member, CliKind::Codex, "# B\nz\n");
    let mut two = DayStats::default();
    two.add(Role::Member, CliKind::Codex, "# C\nw\n");
    two.add(Role::Member, CliKind::Codex, "# A\nv\n");
    one.merge(&two);
    let set = |names: &[&str]| -> BTreeSet<SectionName> {
        names.iter().map(|name| SectionName((*name).to_owned())).collect()
    };

    let counted: Vec<_> = [set(&["A", "B"]), set(&["A"]), set(&["C", "D"]), set(&["D"]), set(&[])]
        .iter()
        .map(|names| one.runs_holding_any(names))
        .collect();

    assert_eq!(counted, vec![3, 2, 1, 0, 0]);
}
