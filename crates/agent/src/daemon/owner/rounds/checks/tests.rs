//! Trusted question evidence retains every issue, including overlapping subjects.

use super::*;
use agent_core::decide::checks::{TestChange, Touch};
use agent_core::state::{ChecksQuestionIssue, ChecksQuestionKind};

#[test]
fn question_evidence_keeps_mixed_kinds_for_the_same_subject_and_unknown_subjects() {
    let path: RepoPath = "tests/zażółć.rs".parse().unwrap();
    let changed = Issue::TestChanged {
        path: path.clone(),
        how: TestChange::Edited { removed: 1 },
    };
    let protected = Issue::ProtectedChanged {
        path,
        change: Touch::Modified,
    };
    let subject = changed.subject();
    let unknown = Subject::Commit {
        commit: "1".repeat(40).parse().unwrap(),
        path: "tests/other.rs".parse().unwrap(),
    };

    assert_eq!(
        question_issues(&[changed, protected], &[subject.clone(), unknown.clone()]),
        vec![
            ChecksQuestionIssue {
                subject: subject.clone(),
                kind: ChecksQuestionKind::TestChanged,
            },
            ChecksQuestionIssue {
                subject,
                kind: ChecksQuestionKind::HumanOnly,
            },
            ChecksQuestionIssue {
                subject: unknown,
                kind: ChecksQuestionKind::HumanOnly,
            },
        ]
    );
}

#[test]
fn question_evidence_keeps_removed_tests_and_markers_human_only() {
    let removed = Issue::RemovedTest {
        name: "old_test".into(),
    };
    let marker = Issue::Marker {
        path: "tests/example.rs".parse().unwrap(),
        marker: markers::Marker::ChecksUnderTest,
        line: 1,
        count: 1,
    };
    let subjects = [removed.subject(), marker.subject(), Subject::NoTests];

    assert_eq!(
        question_issues(&[removed, marker, Issue::NoTests], &subjects),
        subjects
            .into_iter()
            .map(|subject| ChecksQuestionIssue {
                subject,
                kind: ChecksQuestionKind::HumanOnly,
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(question_issues(&[], &[]), []);
}
