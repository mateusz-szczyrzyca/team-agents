-- Human stops and stops recorded before schema 66 have no supplemental row.
CREATE TABLE run_stop_causes (
    run TEXT NOT NULL PRIMARY KEY REFERENCES runs (run),
    cause TEXT NOT NULL CHECK (cause IN (
        'commit_cut', 'round_overdue', 'lead_shift', 'swap', 'outside_round', 'silent_opinion', 'investigation'
    ))
) STRICT, WITHOUT ROWID;
