//! Proposal acknowledgement tests for `answer::send`.

use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Command, Frame, Reply, Response};
use agent_core::questions::Verdict;

use super::*;
use crate::fixtures::task;
use crate::testing::{Answer, FakeDaemon};

#[tokio::test]
async fn send_proposes_and_waits_for_agreement() {
    use super::Delivery;
    use super::Origin;

    let daemon = FakeDaemon::serve(&PathBuf::from("/tmp/fake-daemon.sock"), |request| {
        assert_eq!(
            request.command,
            Command::Answer(AnswerRequest {
                task: task(1),
                number: NonZeroU32::MIN,
                answers: AnswerList::try_from(vec![AnswerInput {
                    question: NonZeroU32::MIN,
                    verdict: Verdict::Accept,
                }])
                .map_err(|_| agent_core::protocol::AnswerListError::Empty)
                .unwrap(),
            })
        );
        Answer::Lines(vec![
            Frame::Response(Response::ok(
                request.id,
                Reply::Proposed {
                    id: "P-1".parse().unwrap(),
                },
            ))
            .to_line()
            .unwrap(),
        ])
    });

    let mut connection = Connection::connect(daemon.socket()).await.unwrap();
    let mut out = Vec::new();

    // Construct WaitingQuestions, Delivery Origin::File and one valid AnswerInput/Verdict
    let waiting_questions = WaitingQuestions {
        number: NonZeroU32::MIN,
        file: PathBuf::from("/tmp/questions.md"),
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
    .map_err(|_| agent_core::protocol::AnswerListError::Empty)
    .unwrap();

    // Call private answer::send
    send(&mut connection, &delivery, list, &mut out).await.unwrap();

    assert_eq!(String::from_utf8(out).unwrap(), "proposed P-1, waits for agreement\n");
}
