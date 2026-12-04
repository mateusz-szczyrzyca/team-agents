//! Cache boundaries and refresh behavior with an injected clock.
use super::*;

fn row(at: &str, chars: usize) -> PromptRow {
    PromptRow {
        run: "run-20261203-120000-aaaa".parse().unwrap(),
        at: at.parse().unwrap(),
        role: Role::Member,
        cli: CliKind::Codex,
        prompt: "é".repeat(chars),
    }
}

#[test]
fn current_day_is_reloaded_after_sixty_seconds_and_closed_days_are_kept() {
    let mut cache = SizeCache::default();
    let zone = Zone::Fixed(time::UtcOffset::from_hms(2, 0, 0).unwrap());
    let now = "2026-12-03T12:00:00Z".parse().unwrap();
    let first = cache
        .refresh_with(now, zone, |_, _| {
            Ok(vec![row("2026-12-01T22:30:00Z", 400), row("2026-12-03T01:00:00Z", 100)])
        })
        .unwrap();
    assert_eq!(first.len(), 2);
    let same = cache
        .refresh_with("2026-12-03T12:00:59Z".parse().unwrap(), zone, |_, _| {
            panic!("cache is fresh")
        })
        .unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    let due = cache
        .refresh_with("2026-12-03T12:01:00Z".parse().unwrap(), zone, |from, to| {
            assert_eq!(from, "2026-12-02T22:00:00Z".parse().unwrap());
            assert_eq!(to, "2026-12-03T22:00:00Z".parse().unwrap());
            Ok(vec![row("2026-12-03T01:00:00Z", 100), row("2026-12-03T12:00:30Z", 300)])
        })
        .unwrap();
    let days: Vec<_> = due
        .values()
        .map(|groups| {
            groups
                .values()
                .map(|stats| stats.role(Role::Member).chars())
                .sum::<u64>()
        })
        .collect();
    assert_eq!(days, vec![400, 400]);
    let rollover = cache
        .refresh_with("2026-12-04T00:00:00Z".parse().unwrap(), zone, |from, to| {
            assert_eq!(from, "2026-12-02T22:00:00Z".parse().unwrap());
            assert_eq!(to, "2026-12-04T22:00:00Z".parse().unwrap());
            Ok(vec![row("2026-12-03T01:00:00Z", 500), row("2026-12-04T00:00:00Z", 700)])
        })
        .unwrap();
    assert_eq!(rollover.len(), 3);
    assert_eq!(
        rollover
            .values()
            .flat_map(BTreeMap::values)
            .map(|s| s.role(Role::Member).chars())
            .collect::<Vec<_>>(),
        vec![400, 500, 700]
    );
}

#[test]
fn days_filter_excludes_old_roles_from_the_legend_and_scale() {
    let now = "2026-12-03T12:00:00Z".parse().unwrap();
    let mut daily = Daily::new();
    let mut old = DayStats::default();
    old.add(Role::Coordinator, CliKind::Claude, &"x".repeat(40000));
    daily.insert(
        Date::from_calendar_date(2026, time::Month::November, 1).unwrap(),
        BTreeMap::from([((Role::Coordinator, CliKind::Claude), old)]),
    );
    let mut current = DayStats::default();
    current.add(Role::Member, CliKind::Codex, &"x".repeat(100));
    daily.insert(
        Date::from_calendar_date(2026, time::Month::December, 3).unwrap(),
        BTreeMap::from([((Role::Member, CliKind::Codex), current)]),
    );
    let body = render(&daily, now, Zone::Utc, &filter::Filters::parse("days=7").unwrap()).unwrap();
    assert!(!body.contains("data-series=\"coordinator\""));
    assert!(body.contains("data-series=\"member\" class=\"series-2\""));
    assert!(!body.contains("40k"));
}

#[test]
fn failed_history_refresh_preserves_the_snapshot_and_retries_when_due() {
    let mut cache = SizeCache::default();
    let now = "2026-12-03T12:00:00Z".parse().unwrap();
    let first = cache
        .refresh_with(now, Zone::Utc, |_, _| Ok(vec![row("2026-12-03T01:00:00Z", 100)]))
        .unwrap();
    let due = "2026-12-03T12:01:00Z".parse().unwrap();
    let missing = std::path::PathBuf::from("missing-history.db");
    let error = cache
        .refresh_with(due, Zone::Utc, |_, _| Err(ReadError::Empty { path: missing.clone() }))
        .unwrap_err();
    assert!(matches!(error, Error::History(ReadError::Empty { path }) if path == missing));
    assert!(Arc::ptr_eq(&first, &cache.days));
    assert_eq!(cache.refreshed, Some(now));
    let retried = cache
        .refresh_with(due, Zone::Utc, |_, _| Ok(vec![row("2026-12-03T01:00:00Z", 300)]))
        .unwrap();
    assert_eq!(
        retried
            .values()
            .flat_map(BTreeMap::values)
            .map(|s| s.role(Role::Member).chars())
            .collect::<Vec<_>>(),
        vec![300]
    );
}

#[test]
fn empty_history_renders_two_charts_with_tables_and_no_series() {
    let now = "2026-12-03T12:00:00Z".parse().unwrap();
    let filters = filter::Filters::parse("").unwrap();
    assert_eq!(filters.days, Some(14));
    assert_eq!(filters.role, None);
    assert_eq!(filters.cli, None);
    let body = render(&Daily::new(), now, Zone::Utc, &filters).unwrap();
    assert_eq!(body.matches("<svg ").count(), 2);
    assert_eq!(body.matches("<summary>Table</summary>").count(), 2);
    assert_eq!(body.matches("No runs in this range.").count(), 2);
    assert!(!body.contains("data-series="));
    let all = filter::Filters::parse("days=all&role=all&cli=all").unwrap();
    assert_eq!(all.days, None);
    assert_eq!(
        dates(now.as_utc().date(), &Daily::new(), &all).unwrap(),
        vec![now.as_utc().date()]
    );
}

#[test]
fn filters_reject_unknown_fields_duplicate_values_and_oversized_queries() {
    assert!(matches!(
        filter::Filters::parse("extra=1"),
        Err(Error::Filter("field", "days, role, cli"))
    ));
    assert!(matches!(filter::Filters::parse("days=7&days=14"), Err(Error::Form(_))));
    assert!(matches!(
        filter::Filters::parse(&"x".repeat(4097)),
        Err(Error::QueryLength)
    ));
}

#[test]
fn tables_show_daily_average_runs_and_longest_in_each_unit() {
    let day = Date::from_calendar_date(2026, time::Month::December, 2).unwrap();
    let mut stats = DayStats::default();
    stats.add(Role::Coordinator, CliKind::Claude, &"é".repeat(400));
    stats.add(Role::Coordinator, CliKind::Claude, &"é".repeat(800));
    let daily = BTreeMap::from([(day, BTreeMap::from([((Role::Coordinator, CliKind::Claude), stats)]))]);
    let body = render(
        &daily,
        "2026-12-03T12:00:00Z".parse().unwrap(),
        Zone::Utc,
        &filter::Filters::parse("days=all").unwrap(),
    )
    .unwrap();
    assert!(body.contains("<td data-day=\"2026-12-02\" data-role=\"coordinator\" data-value=\"600\" data-runs=\"2\" data-longest=\"800\">600 / 2 / 800</td>"));
    assert!(body.contains("<td data-day=\"2026-12-02\" data-role=\"coordinator\" data-value=\"150\" data-runs=\"2\" data-longest=\"200\">150 / 2 / 200</td>"));
}

#[test]
fn day_axis_spaces_distinct_labels_between_both_endpoints() {
    let today = Date::from_calendar_date(2026, time::Month::December, 3).unwrap();
    let days = dates(today, &Daily::new(), &filter::Filters::parse("").unwrap()).unwrap();
    for (count, expected) in [
        (0, vec![]),
        (1, vec!["2026-11-20"]),
        (
            14,
            vec!["2026-11-20", "2026-11-23", "2026-11-26", "2026-11-29", "2026-12-03"],
        ),
    ] {
        let body = chart::chart(&days[..count], &BTreeMap::new(), chart::Measure::Characters).unwrap();
        let labels: Vec<_> = body
            .split("<text ")
            .skip(1)
            .map(|part| part.split_once('>').unwrap().1.split_once("</text>").unwrap().0)
            .filter(|label| label.contains('-'))
            .collect();
        assert_eq!(labels, expected, "day count {count}");
    }
}

#[test]
fn chart_svg_marks_have_explicit_end_tags_for_the_dashboard_crawler() {
    let now = "2026-12-03T12:00:00Z".parse().unwrap();
    let mut cache = SizeCache::default();
    let daily = cache
        .refresh_with(now, Zone::Utc, |_, _| Ok(vec![row("2026-12-03T01:00:00Z", 100)]))
        .unwrap();
    let body = render(&daily, now, Zone::Utc, &filter::Filters::parse("days=all").unwrap()).unwrap();

    for (name, count) in [("line", 12), ("path", 2), ("circle", 2)] {
        assert_eq!(body.matches(&format!("<{name} ")).count(), count);
        assert_eq!(body.matches(&format!("</{name}>")).count(), count);
    }
}

#[test]
fn a_day_without_runs_breaks_the_line_and_has_no_dot() {
    let days: Vec<_> = (1..=4)
        .map(|day| Date::from_calendar_date(2026, time::Month::December, day).unwrap())
        .collect();
    let mut stats = BTreeMap::new();
    for day in [days[0], days[1], days[3]] {
        let mut member = DayStats::default();
        member.add(Role::Member, CliKind::Codex, &"x".repeat(100));
        stats.insert(day, member);
    }
    let body = chart::chart(&days, &stats, chart::Measure::Characters).unwrap();
    let path = body.split_once("<path d=\"").unwrap().1.split_once('"').unwrap().0;
    let commands: String = path.chars().filter(char::is_ascii_alphabetic).collect();
    assert_eq!(commands, "MLM", "path {path}");
    assert_eq!(body.matches("<circle ").count(), 3);
    assert!(!body.contains("data-day=\"2026-12-03\" data-role=\"member\" data-value="));
}

#[test]
fn y_axis_writes_thousands_with_one_decimal_when_a_step_is_half_a_thousand() {
    let day = Date::from_calendar_date(2026, time::Month::December, 3).unwrap();
    let mut coordinator = DayStats::default();
    coordinator.add(Role::Coordinator, CliKind::Claude, &"x".repeat(1800));
    let body = chart::chart(
        &[day],
        &BTreeMap::from([(day, coordinator)]),
        chart::Measure::Characters,
    )
    .unwrap();
    let ticks: Vec<_> = body
        .split("<text x=\"45\" text-anchor=\"end\" ")
        .skip(1)
        .map(|part| part.split_once('>').unwrap().1.split_once("</text>").unwrap().0)
        .collect();
    assert_eq!(ticks, vec!["0", "500", "1k", "1.5k", "2k"]);
}

fn usage_row(at: &str, role: Role, cli: CliKind, first_context: Option<u64>) -> RunUsageRow {
    let usage = agent_core::cli::RunUsage {
        first_context,
        last_context: None,
        tokens_written: None,
        cost_usd: None,
    };
    (
        "run-20261203-120000-aaaa".parse().unwrap(),
        at.parse().unwrap(),
        role,
        cli,
        usage,
    )
}

#[test]
fn reported_first_context_is_summed_per_day_and_group_and_runs_without_it_are_left_out() {
    let mut cache = SizeCache::default();
    let now = "2026-12-03T12:00:00Z".parse().unwrap();

    let usages = cache
        .refresh_usages_with(now, Zone::Utc, |_, _| {
            Ok(vec![
                usage_row("2026-12-02T10:00:00Z", Role::Member, CliKind::Codex, Some(30_000)),
                usage_row("2026-12-02T11:00:00Z", Role::Member, CliKind::Codex, Some(40_000)),
                usage_row("2026-12-02T12:00:00Z", Role::Member, CliKind::Codex, None),
                usage_row("2026-12-03T10:00:00Z", Role::Coordinator, CliKind::Claude, Some(1_000)),
            ])
        })
        .unwrap();
    let fresh = cache
        .refresh_usages_with("2026-12-03T12:00:59Z".parse().unwrap(), Zone::Utc, |_, _| {
            panic!("cache is fresh")
        })
        .unwrap();

    let found: Vec<_> = usages
        .iter()
        .flat_map(|(day, groups)| {
            groups
                .iter()
                .map(move |(group, reported)| (day.to_string(), *group, reported.runs(), reported.tokens()))
        })
        .collect();
    assert_eq!(
        found,
        vec![
            ("2026-12-02".to_owned(), (Role::Member, CliKind::Codex), 2, 70_000),
            ("2026-12-03".to_owned(), (Role::Coordinator, CliKind::Claude), 1, 1_000),
        ]
    );
    assert!(Arc::ptr_eq(&usages, &fresh));
}

/// Serves the rows that started in `[from, to)`, as the history's range query does.
fn started_between(rows: Vec<RunUsageRow>) -> impl FnOnce(Timestamp, Timestamp) -> Result<Vec<RunUsageRow>, ReadError> {
    move |from, to| Ok(rows.into_iter().filter(|(_, at, ..)| *at >= from && *at < to).collect())
}

#[test]
fn usage_written_after_the_rollover_for_a_run_of_a_closed_day_is_counted() {
    let mut cache = SizeCache::default();
    let early = || usage_row("2026-12-02T10:00:00Z", Role::Member, CliKind::Codex, Some(30_000));
    // Started before midnight; its usage row is written when it ends, after the first refresh of the next day.
    let late = usage_row("2026-12-02T23:40:00Z", Role::Member, CliKind::Codex, Some(40_000));

    cache
        .refresh_usages_with(
            "2026-12-02T23:50:00Z".parse().unwrap(),
            Zone::Utc,
            started_between(vec![early()]),
        )
        .unwrap();
    cache
        .refresh_usages_with(
            "2026-12-03T00:01:00Z".parse().unwrap(),
            Zone::Utc,
            started_between(vec![early()]),
        )
        .unwrap();
    let usages = cache
        .refresh_usages_with(
            "2026-12-03T00:02:00Z".parse().unwrap(),
            Zone::Utc,
            started_between(vec![early(), late]),
        )
        .unwrap();

    let closed: Vec<_> = usages
        .iter()
        .filter(|(day, _)| day.to_string() == "2026-12-02")
        .flat_map(|(_, groups)| {
            groups
                .iter()
                .map(|(group, reported)| (*group, reported.runs(), reported.tokens()))
        })
        .collect();
    assert_eq!(closed, vec![((Role::Member, CliKind::Codex), 2, 70_000)]);
}
