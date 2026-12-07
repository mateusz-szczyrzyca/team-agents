# PR #662: intermittent round-add refusal failure

The reviewer gate at commit `77a4fd357c2555586201af7cceb84341dc5f5ab9`
passed 9,243 tests and failed
`daemon::owner::rounds::add_tests::every_refusal_is_answered_with_its_line_in_order`
at `crates/agent/src/daemon/owner/rounds/tests/add.rs:296:5`.
The assertion expected `claude-1 is already in`, but received
`round-20261207-093724-128s is closed: add an agent to an open round`.

The test starts the immediate `work` fake and sends sequential socket requests
without holding the round open. The production `check_add_refusal` checks whether
the round is closed before checking team membership. If the fake finishes between
requests, the membership request therefore receives the closed-round refusal.
Neither the test, the fake, nor that production refusal path changes in this PR.
Changing the existing test requires human approval and remains outside this item.

The other reviewer subsequently ran the full gate on the identical commit:
9,244 tests passed, with formatting, clippy, documentation and all 39 doctests
also passing. Repository finding F-157 records the intermittent failure.
The full failing gate and Rust logs are preserved locally as
`build/pr662-fix2-review-failure-gate.log` and
`build/pr662-fix2-review-failure-rust.log`; build logs are not committed.

A further `agent gate` request at the original commit reused the implementation's
previous passing result, rather than running checks again. This investigation is
committed separately so the correction receives a fresh recorded gate at its own
tip. The PR description records that gate's observed result under Tests and
retains this failure under Flaky checks.
