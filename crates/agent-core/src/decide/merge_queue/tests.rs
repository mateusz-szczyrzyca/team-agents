//! Ordering of approved pull requests across repositories.

use super::*;

#[test]
fn merge_queue_picks_oldest_approval_in_each_repository_and_breaks_ties_by_number() {
    let repo: RepoName = "project".parse().unwrap();
    let other: RepoName = "another".parse().unwrap();
    let early: Timestamp = "2026-12-05T00:00:00Z".parse().unwrap();
    let late: Timestamp = "2026-12-05T01:00:00Z".parse().unwrap();
    let pr = |n| PrNumber::new(std::num::NonZeroU32::new(n).unwrap());
    let cases = [
        (
            vec![
                (repo.clone(), pr(1), late),
                (repo.clone(), pr(8), early),
                (repo.clone(), pr(3), late),
            ],
            vec![(repo.clone(), pr(8))],
        ),
        (
            vec![
                (repo.clone(), pr(8), early),
                (other.clone(), pr(2), late),
                (other.clone(), pr(3), early),
            ],
            vec![(other, pr(3)), (repo.clone(), pr(8))],
        ),
        (
            vec![(repo.clone(), pr(9), early), (repo.clone(), pr(2), early)],
            vec![(repo.clone(), pr(2))],
        ),
        (vec![(repo.clone(), pr(4), late)], vec![(repo.clone(), pr(4))]),
        (
            vec![(repo.clone(), pr(4), late), (repo.clone(), pr(4), late)],
            vec![(repo, pr(4))],
        ),
    ];
    for (approved, expected) in cases {
        assert_eq!(merge_queue(&approved), expected);
        let reversed: Vec<_> = approved.into_iter().rev().collect();
        assert_eq!(merge_queue(&reversed), expected);
    }
    assert_eq!(merge_queue(&[]), Vec::new());
}

fn candidate(number: u32, at: Option<&str>) -> QueueCandidate {
    QueueCandidate {
        pr: PrNumber::new(std::num::NonZeroU32::new(number).unwrap()),
        approved_at: at.map(|text| text.parse().unwrap()),
    }
}

#[test]
fn the_candidate_approved_first_is_next_when_every_candidate_has_a_time() {
    let candidates = [
        candidate(1, Some("2026-12-05T02:00:00Z")),
        candidate(2, Some("2026-12-05T01:00:00Z")),
    ];

    assert_eq!(next_in_repository(&candidates), Some(candidate(2, None).pr));
}

#[test]
fn the_lower_number_is_next_when_a_candidate_has_no_verdict_time() {
    let candidates = [candidate(2, Some("2026-12-05T01:00:00Z")), candidate(1, None)];

    assert_eq!(next_in_repository(&candidates), Some(candidate(1, None).pr));
}

#[test]
fn the_lower_number_is_next_even_when_the_one_without_a_time_has_the_higher_number() {
    let candidates = [candidate(1, Some("2026-12-05T02:00:00Z")), candidate(2, None)];

    assert_eq!(next_in_repository(&candidates), Some(candidate(1, None).pr));
}

#[test]
fn nobody_is_next_in_a_repository_without_candidates() {
    assert_eq!(next_in_repository(&[]), None);
}
