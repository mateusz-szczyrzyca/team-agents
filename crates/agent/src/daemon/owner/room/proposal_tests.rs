//! A proposal is saved before its private wake event is published.
use crate::daemon::owner::{Message, fixture::Daemon};
use agent_core::{
    history::MaxTextBytes,
    protocol::{Command, EventKind, NotifyRequest},
    state::State,
};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
use std::sync::Arc;

#[tokio::test]
async fn a_saved_proposal_publishes_a_vote_free_event() {
    let daemon = Daemon::new(&State::new(), None);
    daemon.append_config("\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\n[supervisors.beta]\ncli = \"claude\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    let mut events = owner.parts.events.subscribe();
    let (reply, result) = tokio::sync::oneshot::channel();
    owner
        .handle(Message::CheckAction {
            by: "alpha".parse().unwrap(),
            command: Command::Notify(NotifyRequest {
                title: "private reason".into(),
                text: "private text".into(),
            }),
            reply,
        })
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Ok(Some("P-1".parse().unwrap())));
    assert_eq!(owner.parts.store.load().await.unwrap(), owner.parts.state);
    let event = match events.try_recv() {
        Ok(event) => Some(event.event),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty) => None,
        Err(error) => panic!("proposal event stream failed: {error}"),
    };
    assert_eq!(
        event,
        Some(EventKind::Proposal {
            id: "P-1".parse().unwrap(),
            by: "alpha".parse().unwrap(),
            command: "notify".into(),
        })
    );
    started.writer.close().unwrap();
}
