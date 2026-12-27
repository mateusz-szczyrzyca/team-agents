//! The history database through the public API of `agent-runtime`: its schema, the migration mechanism, every record
//! written and read back, the writer behind its queue, the failures that must never stop the work, and a writer killed
//! in the middle of a batch. Generated values come from a seeded source: a failure names its seed.

#[cfg(test)]
mod bus_host_migration;
#[cfg(test)]
mod docs;
#[cfg(test)]
mod gate_lock_wait_migration;
#[cfg(test)]
mod gate_rounds;
#[cfg(test)]
mod invariants;
#[cfg(test)]
mod kill;
#[cfg(test)]
mod ledger;
#[cfg(test)]
mod log_page;
#[cfg(test)]
mod logs;
#[cfg(test)]
mod packed_refs_migration;
#[cfg(test)]
mod records;
#[cfg(test)]
mod schema;
#[cfg(test)]
mod sessions;
#[cfg(test)]
mod snapshot_counts;
#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod states;
#[cfg(test)]
mod step_results;
#[cfg(test)]
mod step_results_v61;
#[cfg(test)]
mod support;
#[cfg(test)]
mod tampered;
#[cfg(test)]
mod writer;

#[cfg(test)]
mod notes;

#[cfg(test)]
mod newest_runs;

#[cfg(test)]
mod task_run_records;

#[cfg(test)]
mod running_runs;

#[cfg(test)]
mod redaction;

#[cfg(test)]
mod queries;

#[cfg(test)]
mod search;

#[cfg(test)]
mod retention;

#[cfg(test)]
mod activity;

#[cfg(test)]
mod turn_limit;

#[cfg(test)]
mod disputes;

#[cfg(test)]
mod handover_events;
mod judgements;
#[cfg(test)]
mod judgements_before;
#[cfg(test)]
mod opinions;
#[cfg(test)]
mod plans;
#[cfg(test)]
mod plans_before;
#[cfg(test)]
mod profile_fixture;
#[cfg(test)]
mod profile_rounds;
#[cfg(test)]
mod prompts_between;
#[cfg(test)]
mod split_proposals;
#[cfg(test)]
mod wait_events;
#[cfg(test)]
mod worker_request_damaged;
#[cfg(test)]
mod writer_plans;

#[cfg(test)]
mod run_exits;
#[cfg(test)]
mod run_facts;
#[cfg(test)]
mod run_facts_fixture;
#[cfg(test)]
mod run_usage;
mod team_removal;

#[cfg(test)]
mod no_tool_events;

mod serena_readable;
mod serena_reminded;

#[cfg(test)]
mod commit_cut;
#[cfg(test)]
mod commit_reminder;
#[cfg(test)]
mod context_reminder;

#[cfg(test)]
mod worker_recovery;
mod worker_request_ended;
mod worker_wait;

mod checkpoints;
#[cfg(test)]
mod job_checkpoint;
#[cfg(test)]
mod last_checkpoint;
mod task_agent_changed;

#[cfg(test)]
mod commit_guard_events;
mod gate_plan_unreadable;
mod itemless_work;
#[cfg(test)]
mod outside_round;
#[cfg(test)]
mod plan_unreadable;
mod refused_foreign_merge;
mod review_checklist_events;
mod self_answer_events;
#[cfg(test)]
mod share_events;
#[cfg(test)]
mod split_refused_solo;
mod verify_checkout_removed_event;

mod merge_queue_event;
#[cfg(test)]
mod snapshot_prunes;
#[cfg(test)]
mod writer_snapshot_prunes;

mod stop_causes;

mod round_nothing_woken;

#[cfg(test)]
mod run_roles;
