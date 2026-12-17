use super::*;

#[test]
fn a_failed_gate_is_triaged_when_the_key_is_on_and_a_worker_exists() {
    assert_eq!(
        text_for(GateEnd::Failed, TriageSetting::On, WorkerPool::Configured),
        GateWakeText::Triage
    );
}

#[test]
fn a_failed_gate_keeps_the_usual_text_when_the_key_is_off() {
    assert_eq!(
        text_for(GateEnd::Failed, TriageSetting::Off, WorkerPool::Configured),
        GateWakeText::Usual
    );
}

#[test]
fn a_failed_gate_keeps_the_usual_text_when_no_worker_is_configured() {
    assert_eq!(
        text_for(GateEnd::Failed, TriageSetting::On, WorkerPool::Empty),
        GateWakeText::Usual
    );
}

#[test]
fn a_passed_gate_keeps_the_usual_text_whatever_the_setting() {
    assert_eq!(
        text_for(GateEnd::Passed, TriageSetting::On, WorkerPool::Configured),
        GateWakeText::Usual
    );
}
