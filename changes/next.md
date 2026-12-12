### Bug fixes
- [agent] [agent-core] [agent-runtime] A failed gate keeps the full logs of its steps next to its gate log (gate-N.rust-tests.log), so the cause of a failed test can still be read after the gate's checkout is removed.
