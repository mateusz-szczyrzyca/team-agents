-- A step can be the result of a call: the kind `result`, with the number of the call's step, how it ended, the exit code
-- of a command and how long it took, when the CLI recorded them. The kind and its columns are new, so `steps` is made
-- again; its rows keep their numbers and their order. A step of an earlier kind has no result columns.
CREATE TABLE steps_with_results (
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
INSERT INTO steps_with_results (run, n, at, kind, text, path, tool, detail, action, client, login, cut)
    SELECT run, n, at, kind, text, path, tool, detail, action, client, login, cut FROM steps;
DROP TABLE steps;
-- The triggers of the search index read `steps` by name; with the legacy rule the rename leaves them as they are.
PRAGMA legacy_alter_table = ON;
ALTER TABLE steps_with_results RENAME TO steps;
PRAGMA legacy_alter_table = OFF;
