-- Version 42: how a run's process ended, kept in `run_exits` outside the ledger, like `run_usage`: the exit code of a
-- process that returned one, or the number of the signal that ended it. One row for each run whose process the engine
-- saw end; a run that was cancelled, and a run of a history made before, have none, which reads as "not told".
PRAGMA defer_foreign_keys = ON;
CREATE TABLE run_exits (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    code INTEGER,
    signal INTEGER,
    CHECK ((code IS NULL) <> (signal IS NULL))
) STRICT, WITHOUT ROWID;
