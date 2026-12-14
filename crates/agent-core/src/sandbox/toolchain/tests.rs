//! Requested toolchain parsing contracts.
use super::*;

#[test]
fn requested_toolchain_accepts_channels_and_rejects_malformed_toml() {
    for channel in [
        "1.99.1",
        "custom-é",
        "stable",
        "nightly-2026-12-01",
        "stable-x86_64-unknown-linux-gnu",
    ] {
        let text = format!("[toolchain]\nchannel = '{channel}'\ncomponents = ['clippy']\n");
        assert_eq!(requested_rust_toolchain(&text).expect("valid file"), channel);
    }
    for invalid in ["", "not TOML", "[toolchain]", "[toolchain]\nchannel = 1"] {
        assert!(matches!(requested_rust_toolchain(invalid), Err(ToolchainParseError(_))));
    }
}
