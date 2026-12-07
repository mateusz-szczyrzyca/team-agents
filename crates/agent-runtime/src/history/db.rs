//! The database of the history, opened for writing: its pragmas, its migrations and the transaction a batch of records
//! is written in.

use std::path::Path;
use std::time::Duration;

use agent_core::history::{MaxTextBytes, Record};
use agent_core::snapshot_prune::SnapshotPrune;

use super::judgements::JudgementRecord;
use super::plans::PlanRecord;
use agent_core::log::LogRecord;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use super::error::{OpenError, WriteError};
use super::migrate::{self, Migration};
use super::schema::{DAEMON_LOGS_VERSION, LEDGER_VERSION, MIGRATIONS};
use super::write::{self, DaemonLogs, Ledger};

/// How long the writer waits for a lock another process holds (a reader that checkpoints, a person with `sqlite3`) before
/// the batch fails and is counted as lost.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Where records are written: the database, or whatever stands in for it where a test needs the writer to stall or
/// fail.
pub trait Store: Send + 'static {
    /// Writes a sanitized outside call.
    ///
    /// # Errors
    /// [`super::CallWriteError`] if the row cannot be stored.
    fn write_call(&mut self, _record: &super::CallRecord) -> Result<(), super::CallWriteError> {
        Ok(())
    }

    /// Removes outside calls strictly before the cutoff.
    ///
    /// # Errors
    /// [`super::RetainError`] if cleanup fails.
    fn retain_calls(&mut self, _before: agent_core::state::Timestamp) -> Result<(), super::RetainError> {
        Ok(())
    }

    /// Deletes expired records on the writer connection.
    ///
    /// # Errors
    /// [`super::RetainError`] when cleanup fails; later writes remain possible.
    fn retain(&mut self, _request: &super::Retention) -> Result<(), super::RetainError> {
        Ok(())
    }

    /// Writes `records` as one unit: all of them or none.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write(&mut self, records: &[Record]) -> Result<(), WriteError>;

    /// Writes daemon log `records` as one unit: all of them or none.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write_logs(&mut self, _records: &[LogRecord]) -> Result<(), WriteError> {
        Ok(())
    }

    /// Writes plan `records` as one unit: all of them or none, and each unless it is the task's last one.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write_plans(&mut self, _records: &[PlanRecord]) -> Result<(), WriteError> {
        Ok(())
    }

    /// Writes the `prunes` of snapshots as one unit: all of them or none.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write_snapshot_prunes(&mut self, _prunes: &[SnapshotPrune]) -> Result<(), WriteError> {
        Ok(())
    }

    /// Writes judgement `records` as one unit: all of them or none.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write_judgements(&mut self, _records: &[JudgementRecord]) -> Result<(), WriteError> {
        Ok(())
    }

    /// Writes the usage of runs as one unit: all of them or none.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write_usage(&mut self, _records: &[super::usage::RunUsageRecord]) -> Result<(), WriteError> {
        Ok(())
    }

    /// Writes the exits of runs as one unit: all of them or none.
    ///
    /// # Errors
    /// [`WriteError`] when they cannot be written; none of them is.
    fn write_exits(&mut self, _records: &[super::exits::RunExitRecord]) -> Result<(), WriteError> {
        Ok(())
    }
}

/// The history database, open for writing.
#[derive(Debug)]
pub struct HistoryDb {
    /// The connection: the only one that writes.
    connection: Connection,
    /// The longest text one field keeps.
    limit: MaxTextBytes,
    /// Whether the database has the ledger.
    ledger: Ledger,
    /// Whether the database has the daemon log tables.
    logs: DaemonLogs,
}

impl HistoryDb {
    /// Deletes expired closed rounds and unscoped logs as one transaction.
    ///
    /// # Errors
    /// [`crate::history::RetainError`] when storage refuses cleanup.
    pub fn retain(&mut self, request: &crate::history::Retention) -> Result<(), crate::history::RetainError> {
        super::retention::retain(&mut self.connection, request)
    }

    /// Opens (and makes, and migrates) the database at `path`.
    ///
    /// # Errors
    /// [`OpenError`].
    pub fn open(path: &Path, limit: MaxTextBytes) -> Result<Self, OpenError> {
        Self::open_with(path, MIGRATIONS, limit)
    }

    /// Opens the database at `path` and migrates it with `migrations` instead of the schema of this build.
    ///
    /// A database of a version newer than the last of `migrations` is left as it is: nothing is written to it.
    ///
    /// # Errors
    /// [`OpenError`].
    pub fn open_with(path: &Path, migrations: &[Migration], limit: MaxTextBytes) -> Result<Self, OpenError> {
        migrate::check_order(migrations)?;
        let database = |source| OpenError::Database {
            path: path.to_path_buf(),
            source,
        };
        let mut connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(database)?;
        connection.busy_timeout(BUSY_TIMEOUT).map_err(database)?;
        let found = migrate::version_of(&connection).map_err(database)?;
        let supported = migrate::latest(migrations);
        if found > supported {
            return Err(OpenError::Newer {
                path: path.to_path_buf(),
                found,
                supported,
            });
        }
        let vacuum: u32 = connection
            .pragma_query_value(None, "auto_vacuum", |row| row.get(0))
            .map_err(database)?;
        if vacuum != 1 {
            connection
                .execute_batch("PRAGMA auto_vacuum = FULL; VACUUM;")
                .map_err(database)?;
        }
        let mode: String = connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(database)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(OpenError::NotWal {
                path: path.to_path_buf(),
                mode,
            });
        }
        // The log is flushed at its checkpoints, not at every commit: a crash may lose the last commits, never corrupts.
        connection
            .pragma_update(None, "synchronous", "NORMAL")
            .map_err(database)?;
        connection.pragma_update(None, "foreign_keys", true).map_err(database)?;
        migrate::apply(&mut connection, migrations, path)?;
        let version = migrate::version_of(&connection).map_err(database)?;
        let ledger = if version >= LEDGER_VERSION {
            Ledger::Kept
        } else {
            Ledger::Absent
        };
        let logs = if version >= DAEMON_LOGS_VERSION {
            DaemonLogs::Kept
        } else {
            DaemonLogs::Absent
        };
        Ok(Self {
            connection,
            limit,
            ledger,
            logs,
        })
    }

    /// The longest text one field keeps.
    #[must_use]
    pub const fn limit(&self) -> MaxTextBytes {
        self.limit
    }
}

impl Store for HistoryDb {
    fn write_call(&mut self, record: &super::CallRecord) -> Result<(), super::CallWriteError> {
        super::calls::insert(&self.connection, record)
    }

    fn retain_calls(&mut self, before: agent_core::state::Timestamp) -> Result<(), super::RetainError> {
        super::calls::retain(&self.connection, before)
    }

    fn retain(&mut self, request: &super::Retention) -> Result<(), super::RetainError> {
        Self::retain(self, request)
    }

    fn write(&mut self, records: &[Record]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        for record in records {
            write::insert(&transaction, record, self.limit, self.ledger)?;
        }
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }

    fn write_logs(&mut self, records: &[LogRecord]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        for record in records {
            write::insert_log(&transaction, record, self.limit, self.logs)?;
        }
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }

    fn write_plans(&mut self, records: &[PlanRecord]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        super::plans::insert(&transaction, records)?;
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }

    fn write_snapshot_prunes(&mut self, prunes: &[SnapshotPrune]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        super::snapshot_prunes::insert(&transaction, prunes)?;
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }

    fn write_judgements(&mut self, records: &[JudgementRecord]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        super::judgements::insert(&transaction, records)?;
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }

    fn write_usage(&mut self, records: &[super::usage::RunUsageRecord]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        super::usage::insert(&transaction, records)?;
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }

    fn write_exits(&mut self, records: &[super::exits::RunExitRecord]) -> Result<(), WriteError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| WriteError::Transaction { source })?;
        super::exits::insert(&transaction, records)?;
        transaction
            .commit()
            .map_err(|source| WriteError::Transaction { source })
    }
}
