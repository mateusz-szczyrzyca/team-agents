Prevent a run that reports `STATUS: EXCLUDED` from ending as Done when the bus does not confirm the member was excluded. Only a member the bus shows excluded ends Done through `STATUS: EXCLUDED`.

1. Core
[>] 1.1 Add the `excluded_not_on_bus` log event and its migration
    Files: crates/agent-core/src/log.rs, crates/agent-runtime/src/history/schema.rs, crates/agent-runtime/src/history/050-excluded-not-on-bus.sql, docs/log.md
    For: R3
    Check: cargo test -p agent-core log_event_levels

[>] 1.2 Add `report-excluded` scenario to the fake CLI
    Files: crates/agent-runtime/tests/fixtures/run/fake-claude.sh, crates/agent/tests/fixtures/team-cli.sh
    For: R5
    Check: exists

[>] 1.3 Check the excluded status on the bus in `finished()`
    Files: crates/agent/src/daemon/owner.rs
    For: R1, R2, K1
    Check: cargo clippy -p agent --all-targets --all-features --locked -- -D warnings

2. Tests
[>] 2.1 Write tests for the excluded-on-bus logic
    Files: crates/agent/src/daemon/owner/rounds/tests/excluded_on_bus.rs
    For: R5, K1
    Check: cargo test -p agent excluded_on_bus

3. Finish
[ ] 3.1 Bump versions, update WhatsNew, docs
    Files: Cargo.toml, crates/agent/Cargo.toml, crates/agent-core/Cargo.toml, WhatsNew.md, docs/log.md, README.long.md
    For: R1, R2, R3
    Check: cargo test -p agent-core --lib
