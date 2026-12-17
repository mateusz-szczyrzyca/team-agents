use super::*;

fn results(worker: &str, qualities: impl IntoIterator<Item = Judged>) -> Vec<Outcome> {
    qualities
        .into_iter()
        .enumerate()
        .map(|(index, quality)| Outcome {
            worker: worker.parse().unwrap(),
            request: format!("H{worker}{index}"),
            judged: quality,
        })
        .collect()
}

#[test]
fn judged_words() {
    for (word, expected) in [
        ("brought", Some(Judged::Good)),
        ("report", Some(Judged::Good)),
        ("again", Some(Judged::Bad)),
        ("returned", Some(Judged::Bad)),
        ("conflict", None),
        ("worker_request_requeued", None),
        ("worker_request_returned", None),
        ("unknown-żółć", None),
    ] {
        assert_eq!(judged(word), expected, "{word}");
    }
}

#[test]
fn a_worker_with_half_bad_results_is_poor() {
    let outcomes = results("worker", [Judged::Good; 6].into_iter().chain([Judged::Bad; 6]));
    assert_eq!(
        poor_workers(&outcomes, &BTreeSet::new(), 12, 50),
        BTreeSet::from(["worker".parse().unwrap()])
    );
}

#[test]
fn a_worker_under_the_share_is_not_poor() {
    let outcomes = results("worker", [Judged::Good; 7].into_iter().chain([Judged::Bad; 3]));
    assert_eq!(poor_workers(&outcomes, &BTreeSet::new(), 10, 50), BTreeSet::new());
}

#[test]
fn only_the_latest_results_count() {
    let outcomes = results("worker", [Judged::Bad; 6].into_iter().chain([Judged::Good; 10]));
    assert_eq!(poor_workers(&outcomes, &BTreeSet::new(), 10, 50), BTreeSet::new());
}

#[test]
fn a_worker_with_few_results_is_not_judged() {
    let outcomes = results("worker", [Judged::Bad; 3]);
    assert_eq!(poor_workers(&outcomes, &BTreeSet::new(), 10, 50), BTreeSet::new());
}

#[test]
fn a_rating_turns_a_good_outcome_bad() {
    let outcomes = results("worker", [Judged::Good; 3].into_iter().chain([Judged::Bad; 2]));
    let rated_bad = BTreeSet::from([outcomes[0].request.clone()]);
    assert_eq!(
        poor_workers(&outcomes, &rated_bad, 10, 50),
        BTreeSet::from(["worker".parse().unwrap()])
    );
}

#[test]
fn conflicts_and_interruptions_do_not_count() {
    let words = ["brought"; 4]
        .into_iter()
        .chain(["conflict"; 4])
        .chain(["worker_request_requeued"; 4]);
    let outcomes = results("worker", words.filter_map(judged));
    assert_eq!(outcomes.len(), 4);
    assert_eq!(poor_workers(&outcomes, &BTreeSet::new(), 10, 50), BTreeSet::new());
}

#[test]
fn judgement_off_finds_nobody() {
    let outcomes = results("worker", [Judged::Bad; 10]);
    assert_eq!(poor_workers(&outcomes, &BTreeSet::new(), 0, 50), BTreeSet::new());
}

#[test]
fn each_worker_has_its_own_window_and_threshold() {
    let mut outcomes = results("poor", [Judged::Bad; MIN_JUDGED]);
    outcomes.extend(results("good", [Judged::Good; 10]));
    outcomes.extend(results("poor", [Judged::Good; MIN_JUDGED]));
    assert_eq!(
        poor_workers(&outcomes, &BTreeSet::new(), 8, 50),
        BTreeSet::from(["poor".parse().unwrap()])
    );
    assert_eq!(poor_workers(&outcomes, &BTreeSet::new(), 4, 50), BTreeSet::new());
}

#[test]
fn threshold_boundaries_and_empty_history() {
    let outcomes = results("worker", [Judged::Good; 3].into_iter().chain([Judged::Bad]));
    for (percent, expected) in [(1, true), (25, true), (26, false), (100, false)] {
        assert_eq!(
            poor_workers(&outcomes, &BTreeSet::new(), u32::MAX, percent).contains(&"worker".parse().unwrap()),
            expected
        );
    }
    assert_eq!(poor_workers(&[], &BTreeSet::new(), 10, 50), BTreeSet::new());
    assert_eq!(
        poor_workers(&results("worker", [Judged::Bad; MIN_JUDGED]), &BTreeSet::new(), 10, 100),
        BTreeSet::from(["worker".parse().unwrap()])
    );
}
