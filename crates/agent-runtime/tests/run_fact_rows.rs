//! Enriched profile rows preserve identity, historical filters and late run ends.
#[cfg(test)]
mod tests {
    use agent_core::history::MaxTextBytes;
    use agent_core::kinds::CliKind;
    use agent_core::state::Timestamp;
    use agent_runtime::history::{HistoryDb, ReadError, Reader};

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn fixture(legacy: bool) -> (tempfile::TempDir, std::path::PathBuf, rusqlite::Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        if !legacy {
            let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
            drop(db);
        }
        let raw = rusqlite::Connection::open(&path).unwrap();
        if legacy {
            raw.execute_batch(include_str!("fixtures/history-before-run-usage-v21.sql"))
                .unwrap();
        }
        // Reverse insertion order deliberately differs from the stable run-id tie break.
        for suffix in ["bbbb", "aaaa"] {
            raw.execute("INSERT INTO runs (run,team,task,at,agent,tier,cli,role,why,prompt,worktree,branch,cut) VALUES (?1,'team-20261202-090000-tttt','task-20261202-090000-mmmm','2026-12-02T23:59:00Z','model-a','normal',?2,'member','first_run','p','/w','b','')", rusqlite::params![format!("run-20261202-235900-{suffix}"), if suffix == "aaaa" {"codex"} else {"claude"}]).unwrap();
        }
        raw.execute_batch("INSERT INTO run_ends (run,at,how,outcome,cut) SELECT run,'2026-12-03T00:02:00Z','reported','DONE','' FROM runs WHERE run LIKE '%aaaa'").unwrap();
        (dir, path, raw)
    }

    #[test]
    fn rows_include_late_ends_on_the_start_day_and_keep_identical_facts_distinct() {
        let (_dir, path, raw) = fixture(false);
        let reader = Reader::open(&path).unwrap();
        let from = at("2026-12-02T00:00:00Z");
        let to = at("2026-12-03T00:00:00Z");
        let before = reader.run_fact_rows_between(from, to).unwrap();
        assert_eq!(before.len(), 1);
        raw.execute_batch("INSERT INTO run_ends (run,at,how,outcome,cut) SELECT run,'2026-12-03T00:03:00Z','reported','DONE','' FROM runs WHERE run LIKE '%bbbb'").unwrap();
        let rows = reader.run_fact_rows_between(from, to).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].run.to_string(), "run-20261202-235900-aaaa");
        assert_eq!(rows[1].run.to_string(), "run-20261202-235900-bbbb");
        assert_eq!(rows[0].at, at("2026-12-02T23:59:00Z"));
        assert_eq!(rows[0].cli, CliKind::Codex);
        assert_eq!(rows[1].cli, CliKind::Claude);
        assert_eq!(rows[0].fact, rows[1].fact);
        assert_eq!(rows[0].fact.tokens_written, None);
        assert_eq!(rows[0].fact.last_context, None);
        assert_eq!(
            reader.run_facts_between(from, to).unwrap(),
            rows.iter().map(|r| r.fact.clone()).collect::<Vec<_>>()
        );
        assert_eq!(reader.run_fact_rows_between(to, to).unwrap(), vec![]);
        assert_eq!(reader.run_fact_rows_between(to, from).unwrap(), vec![]);
        assert_eq!(reader.run_fact_rows_between(from, rows[0].at).unwrap(), vec![]);
        assert_eq!(reader.run_fact_rows_between(rows[0].at, to).unwrap(), rows);
    }

    #[test]
    fn legacy_rows_keep_unknown_usage_without_migration() {
        let (_dir, path, raw) = fixture(true);
        let rows = Reader::open(&path)
            .unwrap()
            .run_fact_rows_between(at("2026-12-02T00:00:00Z"), at("2026-12-03T00:00:00Z"))
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cli, CliKind::Codex);
        assert_eq!(rows[0].fact.tokens_written, None);
        assert_eq!(rows[0].fact.calls_with_outcome, 0);
        assert_eq!(
            raw.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
                .unwrap(),
            21
        );
    }

    #[test]
    fn invalid_historical_cli_is_rejected() {
        let (_dir, path, raw) = fixture(false);
        raw.execute_batch("PRAGMA ignore_check_constraints = ON").unwrap();
        raw.execute("UPDATE runs SET cli = 'unknown'", []).unwrap();
        let error = Reader::open(&path)
            .unwrap()
            .run_fact_rows_between(at("2026-12-02T00:00:00Z"), at("2026-12-03T00:00:00Z"))
            .unwrap_err();
        assert!(matches!(
            error,
            ReadError::Value {
                table: "runs",
                column: "cli",
                ..
            }
        ));
    }
}
