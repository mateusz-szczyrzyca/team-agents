//! How often the supervisor's runner asks the daemon (owner 30.12): questions and notifications wake it at once, every
//! other check runs every five minutes.
use super::*;

/// A daemon that answers subscribe, status, show and room polls, and counts the status requests it was sent.
fn serve_counting_status(socket: &Path, statuses: Arc<AtomicUsize>) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket).expect("bind fake socket");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let statuses = Arc::clone(&statuses);
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(request) = serde_json::from_str::<Request>(&line) else {
                        return;
                    };
                    let reply = match request.command {
                        Command::Subscribe(_) => Reply::Subscribed { teams: vec![] },
                        Command::Status(_) => {
                            statuses.fetch_add(1, Ordering::SeqCst);
                            Reply::Teams {
                                teams: vec![team_with_open_rounds(&["round-20261226-223629-aaaa"])],
                            }
                        }
                        Command::Show(_) => Reply::Round {
                            round: Box::new(round_detail("round-20261226-223629-aaaa", None)),
                        },
                        Command::Room(_) => Reply::RoomTurn { assignment: None },
                        _ => return,
                    };
                    send_frame(&mut write, &Frame::Response(Response::ok(request.id, reply))).await;
                }
            });
        }
    })
}

#[tokio::test(start_paused = true)]
async fn the_daemon_is_asked_for_its_status_at_most_every_five_minutes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let statuses = Arc::new(AtomicUsize::new(0));
    let sources = sources_without_daemon(dir.path());
    let daemon = serve_counting_status(&sources.socket, Arc::clone(&statuses));
    let looping = super::super::run::supervise_with_stall(
        sources,
        limits(),
        Some(std::time::Duration::from_mins(30)),
        Arc::new(RecordingRunner::default()),
        Arc::new(CountingNotifier::default()),
    );

    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(290), looping).await else {
        panic!("the loop goes on while the daemon answers");
    };
    daemon.abort();

    assert_eq!(
        statuses.load(Ordering::SeqCst),
        0,
        "neither the liveness probe nor the stall poll asks for the status before five minutes"
    );
}

#[tokio::test(start_paused = true)]
async fn a_status_is_asked_again_after_five_minutes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let statuses = Arc::new(AtomicUsize::new(0));
    let sources = sources_without_daemon(dir.path());
    let daemon = serve_counting_status(&sources.socket, Arc::clone(&statuses));
    let looping = super::super::run::supervise_with_stall(
        sources,
        limits(),
        Some(std::time::Duration::from_mins(30)),
        Arc::new(RecordingRunner::default()),
        Arc::new(CountingNotifier::default()),
    );

    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(310), looping).await else {
        panic!("the loop goes on while the daemon answers");
    };
    daemon.abort();

    let asked = statuses.load(Ordering::SeqCst);
    assert!(
        (1..=2).contains(&asked),
        "the probe and the stall poll each ask once at five minutes: {asked}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_new_notification_wakes_the_supervisor_within_five_seconds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let sources = sources_without_daemon(dir.path());
    std::fs::create_dir_all(&sources.notifications).expect("notifications dir");
    let notifications = sources.notifications.clone();
    let runner = Arc::new(RecordingRunner::default());
    let looping = super::super::run::supervise(
        sources,
        limits(),
        Arc::clone(&runner),
        Arc::new(CountingNotifier::default()),
    );
    let writer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        std::fs::write(
            notifications.join("notification-2026-12-30T180000Z-1.md"),
            "A question\n",
        )
        .expect("notice");
    });

    let Err(_still_looping) = tokio::time::timeout(std::time::Duration::from_secs(7), looping).await else {
        panic!("the loop goes on");
    };
    writer.await.expect("the writer");

    assert_eq!(
        runner.runs.lock().expect("the runs lock").clone(),
        vec![vec![WakeEvent::Notice]],
        "a notification written at 1 s wakes the supervisor by 7 s"
    );
}
