//! The four model CLI adapters through the public API of `agent-runtime`: for each, what it starts for a new and for a
//! resumed run and what it lays down, and what it makes of the recorded output of its CLI (`tests/fixtures/cli/`).

mod agy;
mod call_ends;
mod claude;
mod claude_readings;
mod codex;
mod duplicate_ends;
mod opencode;
mod support;
mod usage;
