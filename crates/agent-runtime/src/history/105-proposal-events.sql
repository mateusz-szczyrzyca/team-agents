-- Admit the proposal_opened, proposal_voted and proposal_resolved events while preserving history, search links and cursors.
PRAGMA defer_foreign_keys = ON;
CREATE TEMP TABLE saved_logs AS SELECT * FROM daemon_logs;
CREATE TEMP TABLE saved_log_rounds AS SELECT * FROM daemon_log_rounds;
DELETE FROM history_search WHERE log IS NOT NULL;
DELETE FROM daemon_log_rounds;
DROP TABLE daemon_logs;
CREATE TABLE daemon_logs (
    id INTEGER PRIMARY KEY,
    first_at TEXT NOT NULL,
    at TEXT NOT NULL,
    level TEXT NOT NULL CHECK (level IN ('error', 'warn', 'info', 'debug')),
    module TEXT NOT NULL CHECK (module <> ''),
    event TEXT NOT NULL CHECK (event IN (
        'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
        'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_log_copy_failed', 'gate_started', 'gate_finished', 'gate_dropped', 'gate_timed_out', 'gate_lock_wait_expired', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'round_nothing_woken', 'plan_check_not_judged', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'records_moved', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'verify_checkout_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'worker_deprioritised', 'worker_restored', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'worker_result_rated', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'acceptance_copy_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'cli_settings_changed', 'packed_refs_not_relocated', 'base_ref_moved', 'test_census_mismatch', 'control_refused', 'member_finished_repeat', 'owner_busy', 'gate_triage_asked', 'gate_triage_not_asked', 'review_checklist_asked', 'review_checklist_ended',
        'run_limits_applied', 'run_limits_not_applied', 'run_cgroup_failed', 'security_check_started', 'security_check_skipped', 'security_check_ended', 'rules_entry_ignored', 'stage_check_finished', 'resource_device_missing',
        'resource_acquired', 'resource_released', 'resource_wait_refused', 'strict_reader_skipped', 'reader_program_missing', 'supervisor_requested', 'room_posted', 'disk_reclaimed', 'proposal_opened', 'proposal_voted', 'proposal_resolved'
    )),
    team TEXT,
    task TEXT,
    run TEXT,
    message TEXT NOT NULL,
    fields TEXT NOT NULL CHECK (json_valid(fields) AND json_type(fields) = 'object'),
    count INTEGER NOT NULL CHECK (count >= 1 AND (level = 'warn' OR count = 1)),
    cut TEXT NOT NULL,
    CHECK (first_at <= at),
    CHECK (run IS NULL OR task IS NOT NULL),
    CHECK (
        (level = 'error' AND event IN (
            'state_save_failed', 'configuration_name_missing', 'daemon_panicked', 'daemon_task_failed',
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed', 'cli_settings_changed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_log_copy_failed', 'gate_timed_out', 'gate_lock_wait_expired',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed', 'round_nothing_woken', 'plan_check_not_judged',
            'coordinator_work_unpublished', 'worker_steps_unread', 'acceptance_copy_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'base_ref_moved', 'test_census_mismatch', 'control_refused', 'owner_busy', 'gate_triage_not_asked',
            'run_limits_not_applied', 'run_cgroup_failed', 'rules_entry_ignored', 'stage_check_finished', 'resource_device_missing', 'resource_wait_refused', 'strict_reader_skipped', 'reader_program_missing'
        ))
        OR (level = 'info' AND event IN (
            'gate_started', 'gate_finished', 'gate_triage_asked', 'review_checklist_asked', 'review_checklist_ended', 'gate_dropped', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'records_moved', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'verify_checkout_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'worker_deprioritised', 'worker_restored', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'worker_result_rated', 'plan_seeded', 'sandbox_applied', 'member_finished_repeat',
            'run_limits_applied', 'security_check_started', 'security_check_skipped', 'security_check_ended', 'stage_check_finished',
            'resource_acquired', 'resource_released', 'supervisor_requested', 'room_posted', 'disk_reclaimed', 'proposal_opened', 'proposal_voted', 'proposal_resolved'
        ))
        OR (level = 'debug' AND event IN ('decision_taken', 'outside_call_completed', 'peer_gone'))
    )
) STRICT;
INSERT INTO daemon_logs SELECT * FROM saved_logs;
DROP TABLE saved_logs;
INSERT INTO daemon_log_rounds SELECT * FROM saved_log_rounds;
DROP TABLE saved_log_rounds;
INSERT INTO history_search(rowid,log,body) SELECT -id,id,message FROM daemon_logs;
CREATE INDEX daemon_logs_by_team ON daemon_logs (team, id) WHERE team IS NOT NULL;
CREATE INDEX daemon_logs_by_task ON daemon_logs (task, id) WHERE task IS NOT NULL;
CREATE INDEX daemon_logs_by_run ON daemon_logs (run, id) WHERE run IS NOT NULL;
CREATE INDEX daemon_logs_by_level ON daemon_logs (level, id);
CREATE INDEX daemon_logs_warn_coalescing ON daemon_logs (event, team, task, run, message, fields, cut)
    WHERE level = 'warn';
CREATE TRIGGER log_search_insert AFTER INSERT ON daemon_logs BEGIN
 INSERT INTO history_search(rowid,log,body) VALUES(-new.id,new.id,new.message);
END;
CREATE TRIGGER log_search_delete AFTER DELETE ON daemon_logs BEGIN
 DELETE FROM history_search WHERE rowid=-old.id;
END;
CREATE TRIGGER log_search_update AFTER UPDATE ON daemon_logs BEGIN
 DELETE FROM history_search WHERE rowid=-old.id;
 INSERT INTO history_search(rowid,log,body) VALUES(-new.id,new.id,new.message);
END;
CREATE INDEX daemon_logs_by_event ON daemon_logs(event,id);
CREATE INDEX daemon_logs_by_time ON daemon_logs((substr(at,1,19)||'.'||substr(CASE WHEN substr(at,20,1)='.' THEN substr(at,21,length(at)-21) ELSE '' END||'000000000',1,9)),id);
CREATE TRIGGER daemon_logs_cursor AFTER INSERT ON daemon_logs BEGIN
 UPDATE history_cursors SET value = max(value, new.id) WHERE name = 'daemon_logs';
END;
