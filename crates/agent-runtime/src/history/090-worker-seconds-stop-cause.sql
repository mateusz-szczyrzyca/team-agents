-- Admit the worker_seconds stop cause while preserving every recorded stop cause.
PRAGMA defer_foreign_keys = ON;
CREATE TEMP TABLE saved_run_stop_causes AS SELECT * FROM run_stop_causes;
DROP TABLE run_stop_causes;
CREATE TABLE run_stop_causes (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    cause TEXT NOT NULL CHECK (cause IN (
        'commit_cut', 'round_overdue', 'lead_shift', 'swap', 'outside_round', 'silent_opinion', 'investigation',
        'worker_seconds'
    ))
) STRICT, WITHOUT ROWID;
INSERT INTO run_stop_causes SELECT * FROM saved_run_stop_causes;
DROP TABLE saved_run_stop_causes;
