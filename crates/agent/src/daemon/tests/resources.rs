//! The device check of `[resources.NAME]` at the daemon's start: a missing device is logged and the daemon starts.

use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::history::Reader;
use serde_json::json;

use super::*;

#[tokio::test]
async fn a_missing_device_is_logged_and_the_daemon_starts() {
    let mut f = Fixture::new(&solo_state(), 3, "done");
    let device = f.home.root().join("dev").join("ttyACM0");
    std::fs::create_dir_all(f.home.rules_dir()).unwrap();
    std::fs::write(
        f.home.rules_dir().join("team-agents.toml"),
        format!("[resources.rp2350]\ndevices = [\"{}\"]\n", device.display()),
    )
    .unwrap();

    f.start().await;
    f.stop().await.unwrap();

    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let missing: Vec<_> = logs
        .iter()
        .filter(|entry| entry.event() == LogEvent::ResourceDeviceMissing)
        .collect();
    assert_eq!(
        missing.len(),
        1,
        "one resource_device_missing row for the missing device"
    );
    assert_eq!(missing[0].level(), LogLevel::Warn);
    assert_eq!(missing[0].fields().get("resource"), Some(&json!("rp2350")));
    assert_eq!(
        missing[0].fields().get("path"),
        Some(&json!(device.display().to_string()))
    );
}
