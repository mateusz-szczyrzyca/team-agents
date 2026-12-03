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
