-- The history of version 72, before the gate_log_copy_failed event: the git boundary fixture followed by migrations 071 and 072.
PRAGMA user_version = 70;

CREATE TABLE teams (
    team TEXT NOT NULL PRIMARY KEY,
    at TEXT NOT NULL,
    repo TEXT NOT NULL,
    base_branch TEXT NOT NULL,
    merge_mode TEXT NOT NULL CHECK (merge_mode IN ('autopilot', 'no_merge')),
    task_list TEXT NOT NULL,
    cut TEXT NOT NULL
) STRICT;

CREATE TABLE plan (
    team TEXT NOT NULL REFERENCES teams (team),
    position INTEGER NOT NULL CHECK (position >= 1),
    agent TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('solo', 'coordinator', 'member', 'worker')),
    how TEXT NOT NULL CHECK (how IN ('named', 'named_by_flag', 'named_by_line', 'drawn', 'configured_order')),
    drawn_among TEXT CHECK (drawn_among IS NULL OR (json_valid(drawn_among) AND json_type(drawn_among) = 'array')),
    CHECK ((how = 'drawn') = (drawn_among IS NOT NULL)),
    PRIMARY KEY (team, position)
) STRICT, WITHOUT ROWID;

CREATE TABLE rounds (
    round TEXT NOT NULL PRIMARY KEY,
    team TEXT NOT NULL,
    at TEXT NOT NULL,
    item TEXT,
    title TEXT,
    description TEXT,
    expected_result TEXT,
    checks TEXT,
    brief TEXT,
    cut TEXT NOT NULL,
    CHECK (
        (item IS NOT NULL AND title IS NOT NULL AND description IS NOT NULL AND brief IS NULL)
        OR (item IS NULL AND title IS NULL AND description IS NULL AND expected_result IS NULL
            AND checks IS NULL AND brief IS NOT NULL)
    )
) STRICT;

CREATE INDEX rounds_by_team ON rounds (team, at);

CREATE TABLE run_rounds (
    run TEXT NOT NULL REFERENCES runs (run),
    position INTEGER NOT NULL CHECK (position >= 1),
    round TEXT NOT NULL,
    PRIMARY KEY (run, position),
    UNIQUE (run, round)
) STRICT, WITHOUT ROWID;

CREATE INDEX run_rounds_by_round ON run_rounds (round, run);

CREATE TABLE launches (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    at TEXT NOT NULL,
    program TEXT NOT NULL,
    args TEXT NOT NULL CHECK (json_valid(args) AND json_type(args) = 'array'),
    working_dir TEXT NOT NULL,
    head TEXT,
    env_names TEXT NOT NULL CHECK (json_valid(env_names) AND json_type(env_names) = 'array'),
    prompt_in_file INTEGER NOT NULL CHECK (prompt_in_file IN (0, 1)),
    cut TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE run_changes (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    head_before TEXT,
    head_after TEXT
) STRICT, WITHOUT ROWID;

CREATE TABLE commits (
    run TEXT NOT NULL REFERENCES run_changes (run),
    n INTEGER NOT NULL CHECK (n >= 1),
    hash TEXT NOT NULL,
    subject TEXT NOT NULL,
    authored_at TEXT NOT NULL,
    cut TEXT NOT NULL,
    PRIMARY KEY (run, n)
) STRICT, WITHOUT ROWID;

CREATE TABLE changed_files (
    run TEXT NOT NULL REFERENCES run_changes (run),
    scope TEXT NOT NULL CHECK (scope IN ('committed', 'uncommitted')),
    path TEXT NOT NULL,
    change TEXT NOT NULL CHECK (change IN ('added', 'deleted', 'modified', 'renamed')),
    renamed_from TEXT,
    is_binary INTEGER NOT NULL CHECK (is_binary IN (0, 1)),
    lines_added INTEGER,
    lines_removed INTEGER,
    CHECK ((change = 'renamed') = (renamed_from IS NOT NULL)),
    CHECK (
        (is_binary = 1 AND lines_added IS NULL AND lines_removed IS NULL)
        OR (is_binary = 0 AND lines_added >= 0 AND lines_removed >= 0)
    ),
    PRIMARY KEY (run, scope, path)
) STRICT, WITHOUT ROWID;

CREATE TABLE run_sessions (
    run TEXT NOT NULL REFERENCES runs (run),
    n INTEGER NOT NULL CHECK (n >= 1),
    at TEXT NOT NULL,
    session TEXT NOT NULL,
    PRIMARY KEY (run, n)
) STRICT, WITHOUT ROWID;

CREATE TABLE history_record_rounds (
    sequence INTEGER NOT NULL REFERENCES history_records (sequence),
    position INTEGER NOT NULL CHECK (position >= 1),
    round TEXT NOT NULL,
    PRIMARY KEY (sequence, position),
    UNIQUE (sequence, round)
) STRICT, WITHOUT ROWID;

CREATE INDEX history_record_rounds_by_round ON history_record_rounds (round, sequence);

CREATE TABLE daemon_log_rounds (
    log INTEGER NOT NULL REFERENCES daemon_logs (id),
    position INTEGER NOT NULL CHECK (position >= 1),
    round TEXT NOT NULL,
    PRIMARY KEY (log, position),
    UNIQUE (log, round)
) STRICT, WITHOUT ROWID;

CREATE INDEX daemon_log_rounds_by_round ON daemon_log_rounds (round, log);

CREATE VIRTUAL TABLE history_search USING fts5(sequence UNINDEXED, log UNINDEXED, run UNINDEXED, task UNINDEXED, body, tokenize='unicode61 remove_diacritics 0');






CREATE TABLE history_cursors (
    name TEXT PRIMARY KEY CHECK (name = 'daemon_logs'),
    value INTEGER NOT NULL CHECK (value >= 0)
) STRICT;

CREATE TABLE run_ends (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    at TEXT NOT NULL,
    how TEXT NOT NULL CHECK (how IN ('reported', 'no_status', 'quota_exhausted', 'rate_limited', 'hung', 'stopped', 'turn_limit')),
    outcome TEXT CHECK (outcome IS NULL OR outcome IN ('DONE', 'QUESTIONS', 'FAILED', 'SLEEPING', 'EXCLUDED')),
    exit_code INTEGER,
    resets_at TEXT,
    final_message TEXT,
    cut TEXT NOT NULL,
    CHECK ((how = 'reported') = (outcome IS NOT NULL)),
    CHECK (exit_code IS NULL OR how = 'no_status'),
    CHECK (resets_at IS NULL OR how = 'quota_exhausted')
) STRICT, WITHOUT ROWID;

CREATE TABLE snapshots (
    round TEXT NOT NULL,
    task TEXT NOT NULL,
    n INTEGER NOT NULL CHECK (n >= 1),
    at TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    head TEXT NOT NULL,
    bytes INTEGER NOT NULL CHECK (bytes >= 0), pruned_at TEXT, prune_reason TEXT CHECK (
    prune_reason IS NULL OR prune_reason IN ('beyond_keep', 'round_merged', 'merged_earlier')
),
    PRIMARY KEY (round, task, n)
) STRICT;

CREATE TABLE plan_versions (
    id INTEGER PRIMARY KEY,
    task TEXT NOT NULL,
    team TEXT NOT NULL,
    run TEXT,
    at TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('version', 'missing', 'unreadable')),
    text TEXT,
    line INTEGER CHECK (line IS NULL OR line >= 1),
    detail TEXT,
    CHECK ((kind = 'version') = (text IS NOT NULL)),
    CHECK ((kind = 'unreadable') = (detail IS NOT NULL)),
    CHECK ((kind = 'unreadable') OR line IS NULL)
) STRICT;

CREATE INDEX plan_versions_by_task ON plan_versions (task, id);

CREATE INDEX plan_versions_by_team ON plan_versions (team, id);

CREATE TABLE step_judgements (
    id INTEGER PRIMARY KEY,
    task TEXT NOT NULL,
    team TEXT NOT NULL,
    run TEXT,
    at TEXT NOT NULL,
    step TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('confirmed', 'declared', 'mismatch')),
    check_line TEXT,
    reason TEXT,
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    output_path TEXT
) STRICT;

CREATE INDEX step_judgements_by_task ON step_judgements (task, id);

CREATE INDEX step_judgements_by_team ON step_judgements (team, id);

CREATE TABLE run_usage (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    first_context INTEGER CHECK (first_context IS NULL OR first_context >= 0),
    last_context INTEGER CHECK (last_context IS NULL OR last_context >= 0),
    tokens_written INTEGER CHECK (tokens_written IS NULL OR tokens_written >= 0),
    cost_usd REAL CHECK (cost_usd IS NULL OR (cost_usd >= 0 AND cost_usd < 1e18))
) STRICT, WITHOUT ROWID;

CREATE TABLE runs (
    run TEXT NOT NULL PRIMARY KEY,
    team TEXT NOT NULL,
    task TEXT NOT NULL,
    at TEXT NOT NULL,
    agent TEXT NOT NULL,
    tier TEXT NOT NULL CHECK (tier IN ('normal', 'worker', 'investigator')),
    cli TEXT NOT NULL CHECK (cli IN ('claude', 'codex', 'gemini', 'opencode')),
    model TEXT,
    role TEXT NOT NULL CHECK (role IN ('solo', 'coordinator', 'member', 'worker', 'reviewer', 'investigator')),
    why TEXT NOT NULL CHECK (why IN (
        'first_run', 'item', 'wake_up', 'request', 'fix_pass', 'review', 'ask_human', 'verdict_missing', 'checks',
        'answers', 'resumed_by_human', 'continuation', 'turn_limit', 'second_opinion'
    )),
    why_item TEXT,
    why_asked_by TEXT,
    why_pass INTEGER,
    why_pr INTEGER,
    prompt TEXT NOT NULL,
    worktree TEXT NOT NULL,
    branch TEXT NOT NULL,
    session TEXT,
    cut TEXT NOT NULL,
    CHECK (
        (why = 'item') = (why_item IS NOT NULL)
        AND (why = 'request' OR why_asked_by IS NULL)
        AND ((why IN ('fix_pass', 'review', 'second_opinion')) = (why_pass IS NOT NULL))
        AND ((why IN ('review', 'second_opinion')) = (why_pr IS NOT NULL))
        AND (why <> 'fix_pass' OR why_pass >= 1)
        AND (why_pass IS NULL OR why_pass >= 0)
        AND (why_pr IS NULL OR why_pr >= 1)
    )
) STRICT;

CREATE INDEX runs_by_team ON runs (team, at);

CREATE INDEX runs_by_task ON runs (task, at);

CREATE INDEX runs_by_agent ON runs(agent,run);

CREATE TABLE run_exits (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    code INTEGER,
    signal INTEGER,
    CHECK ((code IS NULL) <> (signal IS NULL))
) STRICT, WITHOUT ROWID;

CREATE TABLE outside_calls (
    id INTEGER PRIMARY KEY,
    at TEXT NOT NULL,
    tool TEXT NOT NULL CHECK (tool IN ('git', 'agentbus', 'github')),
    operation TEXT NOT NULL CHECK (operation <> ''),
    args TEXT NOT NULL CHECK (json_valid(args) AND json_type(args) = 'array'),
    dir TEXT,
    team TEXT,
    task TEXT,
    run TEXT,
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    code INTEGER,
    outcome TEXT NOT NULL CHECK (outcome IN ('ok', 'failed', 'error')),
    stdout TEXT NOT NULL,
    stdout_bytes INTEGER NOT NULL CHECK (stdout_bytes >= 0),
    stderr TEXT NOT NULL,
    stderr_bytes INTEGER NOT NULL CHECK (stderr_bytes >= 0),
    CHECK (run IS NULL OR task IS NOT NULL)
) STRICT;

CREATE INDEX outside_calls_by_task ON outside_calls (task, id) WHERE task IS NOT NULL;

CREATE INDEX outside_calls_by_at ON outside_calls (at);

CREATE TABLE "steps" (
    run TEXT NOT NULL REFERENCES runs (run),
    n INTEGER NOT NULL CHECK (n >= 1),
    at TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN (
        'message', 'command', 'file_edit', 'bus_call', 'tool_call', 'error', 'info', 'control', 'result'
    )),
    text TEXT,
    path TEXT,
    tool TEXT,
    detail TEXT,
    action TEXT CHECK (action IS NULL OR action IN ('stop', 'pause', 'unpause', 'resume', 'say')),
    client TEXT CHECK (client IS NULL OR client IN ('cli', 'dashboard')),
    login TEXT,
    cut TEXT NOT NULL,
    call INTEGER CHECK (call IS NULL OR call >= 1),
    outcome TEXT CHECK (outcome IS NULL OR outcome IN ('ok', 'failed')),
    exit_code INTEGER,
    duration_ms INTEGER CHECK (duration_ms IS NULL OR duration_ms >= 0),
    CHECK (
        (kind IN ('message', 'command', 'error', 'info') AND text IS NOT NULL AND path IS NULL AND tool IS NULL
            AND detail IS NULL AND action IS NULL AND client IS NULL AND login IS NULL AND call IS NULL
            AND outcome IS NULL AND exit_code IS NULL AND duration_ms IS NULL)
        OR (kind = 'file_edit' AND path IS NOT NULL AND text IS NULL AND tool IS NULL AND detail IS NULL
            AND action IS NULL AND client IS NULL AND login IS NULL AND call IS NULL AND outcome IS NULL
            AND exit_code IS NULL AND duration_ms IS NULL)
        OR (kind IN ('bus_call', 'tool_call') AND tool IS NOT NULL AND detail IS NOT NULL AND text IS NULL
            AND path IS NULL AND action IS NULL AND client IS NULL AND login IS NULL AND call IS NULL
            AND outcome IS NULL AND exit_code IS NULL AND duration_ms IS NULL)
        OR (kind = 'control' AND action IS NOT NULL AND client IS NOT NULL AND text IS NULL AND path IS NULL
            AND tool IS NULL AND detail IS NULL AND ((client = 'dashboard') = (login IS NOT NULL)) AND call IS NULL
            AND outcome IS NULL AND exit_code IS NULL AND duration_ms IS NULL)
        OR (kind = 'result' AND text IS NOT NULL AND call IS NOT NULL AND outcome IS NOT NULL AND path IS NULL
            AND tool IS NULL AND action IS NULL AND client IS NULL AND login IS NULL)
    ),
    PRIMARY KEY (run, n)
) STRICT, WITHOUT ROWID;

CREATE TABLE run_stop_causes (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    cause TEXT NOT NULL CHECK (cause IN (
        'commit_cut', 'round_overdue', 'lead_shift', 'swap', 'outside_round', 'silent_opinion', 'investigation'
    ))
) STRICT, WITHOUT ROWID;

CREATE TABLE history_records (
    sequence INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN (
        'split_decision', 'team', 'round', 'run', 'launch', 'step', 'run_end', 'run_stop_cause', 'changes', 'session',
        'gate', 'checked', 'pull_opened', 'pull_pushed', 'pull_ready', 'review_asked', 'review_submitted',
        'finding_explained', 'finding_accepted', 'finding_rejected', 'finding_raised',
        'second_opinion_asked', 'second_opinion_ended', 'finding_confirmed', 'finding_not_confirmed',
        'fix_pass_started', 'pull_approved', 'pull_merged', 'pull_handed_over', 'pull_closed', 'question_asked',
        'question_answered', 'controlled', 'serena_reminded', 'notified', 'round_closed', 'team_ended', 'checkpoint', 'lost'
    )),
    key TEXT,
    at TEXT NOT NULL,
    team TEXT NOT NULL,
    payload TEXT,
    cut TEXT NOT NULL,
    CHECK ((kind IN ('team', 'round', 'run', 'launch', 'step', 'run_end', 'run_stop_cause', 'changes', 'session')) = (payload IS NULL)),
    CHECK (payload IS NULL OR (json_valid(payload) AND json_type(payload) = 'object' AND json_extract(payload, '$.event') = kind)),
    CHECK (payload IS NOT NULL OR cut = ''),
    CHECK (key IS NOT NULL OR payload IS NOT NULL)
) STRICT;

CREATE UNIQUE INDEX history_records_by_key ON history_records (kind, team, key) WHERE key IS NOT NULL;

CREATE INDEX history_records_by_team ON history_records (team, sequence);

CREATE TRIGGER history_search_insert AFTER INSERT ON history_records BEGIN
 INSERT INTO history_search(rowid,sequence,run,task,body) SELECT h.sequence,h.sequence,
CASE WHEN h.kind IN ('run','launch','run_end','changes','run_stop_cause') THEN h.key
     WHEN h.kind IN ('step','session') THEN substr(h.key,1,instr(h.key,'/')-1) END AS run,
json_extract(h.payload,'$.task') AS task,
coalesce(h.key,'') || ' ' || coalesce((SELECT group_concat(value,' ') FROM json_tree(h.payload) WHERE type='text'),'') || ' ' || coalesce(CASE h.kind
 WHEN 'run' THEN (SELECT prompt FROM runs WHERE run=h.key)
 WHEN 'step' THEN (SELECT coalesce(text,'') || ' ' || coalesce(detail,'') || ' ' || coalesce(path,'') || ' ' || coalesce(tool,'') || ' ' || coalesce(action,'') || ' ' || coalesce(login,'') FROM steps WHERE run=substr(h.key,1,instr(h.key,'/')-1) AND n=CAST(substr(h.key,instr(h.key,'/')+1) AS INTEGER))
 WHEN 'run_end' THEN (SELECT final_message FROM run_ends WHERE run=h.key)
 WHEN 'team' THEN (SELECT task_list FROM teams WHERE team=h.key)
 WHEN 'round' THEN (SELECT coalesce(brief,'') || ' ' || coalesce(title,'') || ' ' || coalesce(description,'') FROM rounds WHERE round=h.key)
END,'') AS body
FROM history_records h WHERE sequence=new.sequence;
END;

CREATE TRIGGER history_search_delete AFTER DELETE ON history_records BEGIN
 DELETE FROM history_search WHERE rowid=old.sequence;
END;

CREATE TRIGGER history_search_update AFTER UPDATE ON history_records BEGIN
 DELETE FROM history_search WHERE rowid=old.sequence;
 INSERT INTO history_search(rowid,sequence,run,task,body) SELECT h.sequence,h.sequence,
CASE WHEN h.kind IN ('run','launch','run_end','changes','run_stop_cause') THEN h.key
     WHEN h.kind IN ('step','session') THEN substr(h.key,1,instr(h.key,'/')-1) END AS run,
json_extract(h.payload,'$.task') AS task,
coalesce(h.key,'') || ' ' || coalesce((SELECT group_concat(value,' ') FROM json_tree(h.payload) WHERE type='text'),'') || ' ' || coalesce(CASE h.kind
 WHEN 'run' THEN (SELECT prompt FROM runs WHERE run=h.key)
 WHEN 'step' THEN (SELECT coalesce(text,'') || ' ' || coalesce(detail,'') || ' ' || coalesce(path,'') || ' ' || coalesce(tool,'') || ' ' || coalesce(action,'') || ' ' || coalesce(login,'') FROM steps WHERE run=substr(h.key,1,instr(h.key,'/')-1) AND n=CAST(substr(h.key,instr(h.key,'/')+1) AS INTEGER))
 WHEN 'run_end' THEN (SELECT final_message FROM run_ends WHERE run=h.key)
 WHEN 'team' THEN (SELECT task_list FROM teams WHERE team=h.key)
 WHEN 'round' THEN (SELECT coalesce(brief,'') || ' ' || coalesce(title,'') || ' ' || coalesce(description,'') FROM rounds WHERE round=h.key)
END,'') AS body
FROM history_records h WHERE sequence=new.sequence;
END;

CREATE TABLE daemon_logs (
    id INTEGER PRIMARY KEY,
    first_at TEXT NOT NULL,
    at TEXT NOT NULL,
    level TEXT NOT NULL CHECK (level IN ('error', 'warn', 'info', 'debug')),
    module TEXT NOT NULL CHECK (module <> ''),
    event TEXT NOT NULL CHECK (event IN (
        'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
        'bus_down', 'git_call_failed', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'packed_refs_not_relocated', 'test_census_mismatch'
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
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed',
            'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'test_census_mismatch'
        ))
        OR (level = 'info' AND event IN (
            'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded', 'sandbox_applied'
        ))
        OR (level = 'debug' AND event IN ('decision_taken', 'outside_call_completed', 'peer_gone'))
    )
) STRICT;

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


-- Admit the control_refused daemon log event while preserving history and search links.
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
        'bus_down', 'git_call_failed', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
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
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed',
            'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
        ))
        OR (level = 'info' AND event IN (
            'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded', 'sandbox_applied'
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

-- Admit the git_boundary_refused daemon log event while preserving history and search links.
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
        'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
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
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed',
            'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
        ))
        OR (level = 'info' AND event IN (
            'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded', 'sandbox_applied'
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

PRAGMA user_version = 72;

-- Admit the gate_lock_wait_expired daemon log event while preserving history and search links.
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
        'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out', 'gate_lock_wait_expired', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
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
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_timed_out', 'gate_lock_wait_expired',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed',
            'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
        ))
        OR (level = 'info' AND event IN (
            'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded', 'sandbox_applied'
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

-- Admit the gate_log_copy_failed daemon log event while preserving history and search links.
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
        'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_log_copy_failed', 'gate_timed_out', 'gate_lock_wait_expired', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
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
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_log_copy_failed', 'gate_timed_out', 'gate_lock_wait_expired',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed',
            'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
        ))
        OR (level = 'info' AND event IN (
            'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded', 'sandbox_applied'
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

PRAGMA user_version = 74;

-- Admit the records_moved daemon log event while preserving history and search links.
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
        'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_log_copy_failed', 'gate_timed_out', 'gate_lock_wait_expired', 'gate_dirty_tree',
        'state_save_failed', 'questions_file_invalid', 'configuration_name_missing', 'restart_corrected',
        'request_refused', 'daemon_panicked', 'daemon_task_failed', 'team_not_started', 'notification_failed',
        'history_record_incomplete', 'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed',
        'run_started', 'run_ended', 'daemon_started', 'daemon_outage_recorded', 'records_moved', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated',
        'questions_answered', 'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late',
        'notification_sent', 'questions_file_opened', 'build_directory_removed', 'decision_taken',
        'outside_call_completed', 'peer_gone', 'github_step_waiting', 'github_step_resumed', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
        'task_handed_over', 'task_waits_for_agent', 'worker_request_damaged', 'run_no_tool_retry',
        'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'investigation_kind_unknown', 'findings_shown', 'findings_unavailable', 'investigation_undelivered', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_given', 'share_reminded', 'share_returned', 'share_dropped', 'run_outside_round',
        'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'plan_check_lock_busy', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step', 'merge_queue_next',
        'merge_base_updated', 'merge_base_gate_failed', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded',
        'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
        'sandbox_applied', 'sandbox_unavailable', 'bus_host_failed', 'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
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
            'team_not_started', 'notification_failed', 'sandbox_unavailable', 'bus_host_failed'
        ))
        OR (level = 'warn' AND event IN (
            'cli_output_unreadable', 'run_ended_without_status', 'run_no_tool_failed', 'run_hung', 'run_quota_exhausted', 'run_rate_limited',
            'bus_down', 'git_call_failed', 'git_boundary_refused', 'github_call_failed', 'gate_cannot_start', 'gate_log_copy_failed', 'gate_timed_out', 'gate_lock_wait_expired',
            'gate_dirty_tree', 'questions_file_invalid', 'restart_corrected', 'request_refused',
            'history_record_incomplete', 'github_step_waiting', 'snapshot_failed', 'snapshot_large', 'delivery_closed',
            'worker_request_damaged', 'worktree_switch_refused', 'publish_off_branch', 'checkpoint_failed', 'investigation_kind_unknown', 'findings_unavailable', 'investigation_undelivered', 'itemless_work_unpublished', 'plan_unreadable_told', 'split_refused_solo', 'gate_plan_unreadable', 'share_returned',
            'commit_guard_off', 'commit_guard_bypassed', 'questions_self_answered', 'excluded_not_on_bus', 'publish_foreign_commits', 'commit_refused_foreign_merge', 'commit_refused_worker_step',
            'merge_base_gate_failed',
            'coordinator_work_unpublished', 'worker_steps_unread', 'serena_reminder_refused',
            'packed_refs_not_relocated', 'test_census_mismatch', 'control_refused'
        ))
        OR (level = 'info' AND event IN (
            'team_changed', 'team_removed', 'round_changed', 'item_phase_changed', 'task_status_changed', 'run_started', 'run_ended',
            'daemon_started', 'daemon_outage_recorded', 'records_moved', 'daemon_stop_requested', 'daemon_stopped', 'request_delegated', 'questions_answered',
            'control_used', 'serena_reminded', 'checks_decided', 'reviews_requested', 'review_report_late', 'notification_sent',
            'questions_file_opened', 'build_directory_removed', 'github_step_resumed', 'task_handed_over',
            'task_waits_for_agent', 'run_no_tool_retry', 'commit_reminded', 'commit_followed', 'context_reminded', 'commit_cut', 'worker_request_returned', 'worker_request_requeued', 'worker_wait_returned', 'worker_request_ended', 'task_agent_changed', 'task_wait_for_free_agent', 'worktree_switched', 'investigation_started', 'investigation_answered', 'investigation_requeued', 'investigation_failed', 'merge_conflict_investigated', 'findings_shown', 'shift_no_free_agent', 'publish_skipped', 'members_traded', 'share_given', 'share_reminded', 'share_dropped', 'run_outside_round', 'plan_check_lock_busy', 'merge_queue_next', 'merge_base_updated', 'release_commit_made', 'release_conflict_resolved', 'worker_step_given', 'worker_step_waiting', 'worker_step_handed_back', 'plan_seeded', 'sandbox_applied'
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

PRAGMA user_version = 75;
