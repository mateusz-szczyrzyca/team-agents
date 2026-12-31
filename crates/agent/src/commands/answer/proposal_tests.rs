//! Proposal acknowledgement tests for `answer::send`.

use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Command, Reply};
use agent_core::questions::Verdict;

use super::super::proposal_tests::negotiated_daemon;
use super::*;
use crate::fixtures::task;

#[tokio::test]
async fn send_proposes_and_waits_for_agreement() {
    use super::Delivery;
    use super::Origin;

    let directory = tempfile::tempdir().unwrap();
    let received_answer = Arc::new(AtomicBool::new(false));
    let observed_answer = Arc::clone(&received_answer);
    let daemon = negotiated_daemon(&directory, move |request| {
        if matches!(request.command, Command::Answer(_)) {
            observed_answer.store(true, Ordering::SeqCst);
            assert_eq!(
                request.command,
                Command::Answer(AnswerRequest {
                    task: task(1),
                    number: NonZeroU32::MIN,
                    answers: AnswerList::try_from(vec![AnswerInput {
                        question: NonZeroU32::MIN,
                        verdict: Verdict::Accept,
                    }])
                    .unwrap(),
                })
            );
        }
        Reply::Proposed {
            id: "P-1".parse().unwrap(),
        }
    });

    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    let waiting_questions = WaitingQuestions {
        number: NonZeroU32::MIN,
        file: directory.path().join("questions.md"),
    };

    let delivery = Delivery {
        task: task(1),
        open: &waiting_questions,
        origin: Origin::File,
    };

    let list = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::Accept,
    }])
    .unwrap();

    send(&mut connection, &delivery, list, &mut out).await.unwrap();

    assert!(received_answer.load(Ordering::SeqCst), "the daemon received Answer");
    assert_eq!(String::from_utf8(out).unwrap(), "proposed P-1, waits for agreement\n");
}
