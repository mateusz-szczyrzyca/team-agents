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
