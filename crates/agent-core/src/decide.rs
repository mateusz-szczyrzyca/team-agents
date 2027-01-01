//! The decisions of the harness: who is in a team and who coordinates it ([`team`]), which item goes to which member
//! ([`assign`]), what the checks before a review find in a round ([`checks`]), what happens next in the round of one
//! item ([`round`]), how a finished run is told apart ([`outcome`]), whether a run that ends done goes back for its
//! task's plan ([`plan`]), whether the branch of a lead that waits is
//! published, gated or sent back ([`publish`]), how long a failed step waits before it is tried again ([`retry`]) and
//! what comes next before merging an approved per-item pull request ([`before_merge`]).
//!
//! Every decision is a pure function of its arguments — the clock and the random source included — and returns
//! what the daemon is to do, never doing it: no file, process or network is touched here (`docs/architecture.md`).

pub mod acceptance;
pub mod account_candidates;
pub mod account_hold;
pub mod account_pause;
pub mod account_slot;
pub mod agreement;
pub mod asleep;
pub mod assign;
pub mod before_merge;
pub mod bus_records;
pub mod busy;
pub mod checklist;
pub mod checks;
pub mod commit_guard;
pub mod commit_reminder;
pub mod context;
pub mod context_reminder;
pub mod control;
pub mod delivered;
pub mod delivery;
pub mod description_items;
pub mod disclosure;
pub mod findings;
pub mod fix;
pub mod foreign_commits;
pub mod gate_wake;
pub mod idle;
pub mod ladder;
pub mod last_step;
pub mod limit;
pub mod loop_failures;
pub mod merge_queue;
pub mod merge_refusal;
pub mod merged_pull;
pub mod no_tool_call;
pub mod opinion;
pub mod outcome;
pub mod part;
pub mod plan;
pub mod pool;
pub mod produced_list;
pub mod publish;
pub mod refusal;
pub mod rejection;
pub mod release_commits;
pub mod release_merge;
pub mod reminders;
pub mod replacement;
pub mod resources;
pub mod restart;
pub mod retry;
pub mod reviewer;
pub mod round;
pub mod round_limit;
pub mod security;
pub mod self_answer;
pub mod session_account;
pub mod share;
pub mod shift;
pub mod slot;
pub mod split;
pub mod stuck;
pub mod team;
pub mod turn;
pub mod visible;

pub mod wait;
pub mod worker_result;
pub mod worker_steps;
pub mod worker_time;
pub mod worker_wait;

/// Deterministic assignment of investigators to any team activity.
pub mod investigator;

/// Bounded recovery of requests whose worker supplied no result.
pub mod worker_recovery;

/// Judgement of recent worker results for pool ordering.
pub mod worker_quality;
