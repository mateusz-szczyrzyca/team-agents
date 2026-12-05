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
