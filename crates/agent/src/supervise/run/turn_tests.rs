//! Room assignments use the existing busy and hourly-limited event queue.
use super::*;
use std::num::NonZeroU32;

/// A run finishes when the test releases a permit.
#[derive(Default)]
struct Runner {
    calls: std::sync::Mutex<Vec<Vec<WakeEvent>>>,
    release: tokio::sync::Notify,
}
impl ModelRun for Runner {
    async fn run(&self, events: Vec<WakeEvent>) -> Result<(), RunFailure> {
        self.calls.lock().unwrap().push(events);
        self.release.notified().await;
        Ok(())
    }
}
fn limits(count: u32) -> Limits {
    Limits {
        runs_per_hour: NonZeroU32::new(count).unwrap(),
        run_length: Duration::from_mins(20),
    }
}
#[tokio::test]
async fn a_part_waits_behind_a_running_event_run() {
    let runner = Arc::new(Runner::default());
    let mut wakes = Wakeups::new(limits(6), Arc::clone(&runner), Arc::new(Quiet));
    wakes.offer(WakeEvent::Notice).await.unwrap();
    wakes.offer_turn("M-1".parse().unwrap()).await.unwrap();
    wakes.offer_turn("M-1".parse().unwrap()).await.unwrap();
    assert_eq!(
        wakes.supervision.clone().finish(Duration::ZERO),
        Step::Start(vec![WakeEvent::Room])
    );
    assert!(wakes.running.0.is_some());
    runner.release.notify_one();
    let result = wakes.await_run().await;
    wakes.complete_run(result).await.unwrap();
    runner.release.notify_one();
    let result = wakes.await_run().await;
    wakes.complete_run(result).await.unwrap();
    assert_eq!(
        *runner.calls.lock().unwrap(),
        vec![vec![WakeEvent::Notice], vec![WakeEvent::Room]]
    );
}
#[tokio::test(start_paused = true)]
async fn a_rate_limited_part_waits_for_the_existing_hourly_budget() {
    let runner = Arc::new(Runner::default());
    let mut wakes = Wakeups::new(limits(1), Arc::clone(&runner), Arc::new(Quiet));
    wakes.offer(WakeEvent::Notice).await.unwrap();
    runner.release.notify_one();
    let result = wakes.await_run().await;
    wakes.complete_run(result).await.unwrap();
    wakes.offer_turn("M-1".parse().unwrap()).await.unwrap();
    assert!(wakes.running.0.is_none());
    assert_eq!(wakes.supervision.next_start(), Some(Duration::from_mins(60)));
    tokio::time::advance(Duration::from_mins(60)).await;
    let step = wakes.supervision.poll(wakes.clock.elapsed());
    assert_eq!(step, Step::Start(vec![WakeEvent::Room]));
    wakes.dispatch(step).await.unwrap();
    runner.release.notify_one();
    let result = wakes.await_run().await;
    wakes.complete_run(result).await.unwrap();
    assert_eq!(runner.calls.lock().unwrap().len(), 2);
}
