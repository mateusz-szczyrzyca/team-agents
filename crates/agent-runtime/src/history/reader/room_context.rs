//! Complete retained room context, independent of the bounded state cache.
use super::{ReadError, Reader, Row_, query};
use agent_core::log::LogEvent;
use agent_core::state::{RoomEntry, RoomId};
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::BTreeMap;

/// One consistent history snapshot for a supervisor's part of a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomContext {
    /// Up to fifty retained entries before the initiating message, oldest first.
    preceding: Vec<RoomEntry>,
    /// The initiating message and every entry through the requested boundary.
    turn: Vec<RoomEntry>,
}
impl RoomContext {
    /// Retained context before the initiating message, oldest first.
    #[must_use]
    pub fn preceding(&self) -> &[RoomEntry] {
        &self.preceding
    }
    /// Complete turn context, including the initiating message, oldest first.
    #[must_use]
    pub fn turn(&self) -> &[RoomEntry] {
        &self.turn
    }
}
/// One bounded page of a retained room context; further pages follow while
/// [`RoomContextPage::has_more`] holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomContextPage {
    /// The context read for this page.
    context: RoomContext,
    /// Whether at least one further page follows this one.
    more: bool,
}
impl RoomContextPage {
    /// The context read for this page.
    #[must_use]
    pub fn context(&self) -> &RoomContext {
        &self.context
    }
    /// Whether a further page follows; the caller resumes with this page's last turn entry.
    #[must_use]
    pub fn has_more(&self) -> bool {
        self.more
    }
}
/// Why a complete context cannot be supplied; partial turns are never returned.
#[derive(Debug, thiserror::Error)]
pub enum RoomContextError {
    /// The persisted room sequence cannot advance to the requested boundary.
    #[error(transparent)]
    Sequence(#[from] agent_core::state::InvalidRoomId),
    /// The database or a persisted room entry cannot be read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// Required entries are absent or ambiguous, or the boundary precedes its start.
    #[error("retained room history is unavailable for {first} through {through}")]
    Unavailable {
        /// The initiating room message.
        first: RoomId,
        /// The last entry required by the caller.
        through: RoomId,
    },
}
impl Reader {
    /// Reads the initiating message, all entries through `through`, and fifty preceding entries.
    /// Reads bounded pages in one SQLite snapshot, without consulting the room state cache.
    ///
    /// # Errors
    /// Returns [`RoomContextError::Unavailable`] if required retained history is missing or ambiguous;
    /// returns [`RoomContextError::Read`] for invalid stored data or database failures.
    pub fn room_context(&self, first: &RoomId, through: &RoomId) -> Result<RoomContext, RoomContextError> {
        let unavailable = || RoomContextError::Unavailable {
            first: first.clone(),
            through: through.clone(),
        };
        if through < first {
            return Err(unavailable());
        }
        let snapshot = self.snapshot("daemon_logs")?;
        if super::version_of(&snapshot).map_err(query("daemon_logs"))? < super::DAEMON_LOGS_VERSION {
            return Err(unavailable());
        }
        let Some(start) = anchor(&snapshot, first)? else {
            return Err(unavailable());
        };
        let Some(end) = anchor(&snapshot, through)? else {
            return Err(unavailable());
        };
        let mut preceding = page(&snapshot, Page::Before(start))?;
        preceding.reverse();
        let mut cursor = 0;
        let mut wanted = first.clone();
        let mut turn = Vec::new();
        loop {
            let entries = page(
                &snapshot,
                Page::Turn {
                    start,
                    end,
                    after: cursor,
                },
            )?;
            if entries.is_empty() {
                return Err(unavailable());
            }
            for (row, entry) in entries {
                if entry.id != wanted {
                    return Err(unavailable());
                }
                cursor = row;
                let complete = &entry.id == through;
                turn.push(entry);
                if complete {
                    return Ok(RoomContext {
                        preceding: preceding.into_iter().map(|(_, entry)| entry).collect(),
                        turn,
                    });
                }
                wanted = RoomId::next(Some(&wanted)).map_err(RoomContextError::Sequence)?;
            }
        }
    }
    /// Reads one bounded page of a turn's complete context: at most thirty-two turn entries,
    /// and the fifty preceding entries on the initial page only.
    ///
    /// `after` resumes a previous page with that page's last turn entry; `None` reads the
    /// initial page.
    ///
    /// # Errors
    /// Returns [`RoomContextError::Unavailable`] if required retained history is missing or
    /// ambiguous, or the cursor anchor is outside the turn bounds, missing or ambiguous;
    /// returns [`RoomContextError::Read`] for invalid stored data or database failures.
    pub fn room_context_page(
        &self,
        first: &RoomId,
        through: &RoomId,
        after: Option<&RoomId>,
    ) -> Result<RoomContextPage, RoomContextError> {
        let unavailable = || RoomContextError::Unavailable {
            first: first.clone(),
            through: through.clone(),
        };
        if through < first || after.is_some_and(|id| id < first || id >= through) {
            return Err(unavailable());
        }
        let snapshot = self.snapshot("daemon_logs")?;
        if super::version_of(&snapshot).map_err(query("daemon_logs"))? < super::DAEMON_LOGS_VERSION {
            return Err(unavailable());
        }
        let start = anchor(&snapshot, first)?.ok_or_else(unavailable)?;
        let end = anchor(&snapshot, through)?.ok_or_else(unavailable)?;
        let (cursor, mut wanted) = match after {
            Some(id) => (anchor(&snapshot, id)?.ok_or_else(unavailable)?, RoomId::next(Some(id))?),
            None => (0, first.clone()),
        };
        if start > end || (after.is_some() && (cursor < start || cursor >= end)) {
            return Err(unavailable());
        }
        let mut preceding = if after.is_none() {
            page(&snapshot, Page::Before(start))?
        } else {
            Vec::new()
        };
        preceding.reverse();
        let mut turn = Vec::new();
        let mut more = true;
        for (_, entry) in page(
            &snapshot,
            Page::Turn {
                start,
                end,
                after: cursor,
            },
        )?
        .into_iter()
        .take(32)
        {
            if entry.id != wanted {
                return Err(unavailable());
            }
            more = &entry.id != through;
            turn.push(entry);
            if !more {
                break;
            }
            wanted = RoomId::next(Some(&wanted))?;
        }
        if turn.is_empty() {
            return Err(unavailable());
        }
        Ok(RoomContextPage {
            context: RoomContext {
                preceding: preceding.into_iter().map(|(_, entry)| entry).collect(),
                turn,
            },
            more,
        })
    }
}
/// Reads an unambiguous room identifier; repeated IDs cannot identify a room generation.
fn anchor(snapshot: &Transaction<'_>, id: &RoomId) -> Result<Option<i64>, ReadError> {
    snapshot
        .query_row(
            "SELECT MIN(id) FROM daemon_logs WHERE event = ? AND json_extract(fields, '$.entry.id') = ? HAVING COUNT(*) = 1",
            params![LogEvent::RoomPosted.to_string(), id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(query("daemon_logs"))
}
/// Bounded pages, selected in the same read transaction as their anchor.
#[derive(Clone, Copy)]
enum Page {
    /// At most fifty entries preceding the initiating message.
    Before(i64),
    /// At most sixty-four entries between the inclusive boundaries, after the cursor.
    Turn {
        /// Inclusive history row bound for the initiating message.
        start: i64,
        /// Inclusive history row bound for the requested final entry.
        end: i64,
        /// Exclusive history row cursor from the preceding page.
        after: i64,
    },
}
/// Decodes complete entries rather than the separately bounded log message column.
fn page(snapshot: &Transaction<'_>, position: Page) -> Result<Vec<(i64, RoomEntry)>, ReadError> {
    let (sql, bounds) = match position {
        Page::Before(start) => (
            "SELECT id, fields FROM daemon_logs WHERE event = ?1 AND id < ?2 ORDER BY id DESC LIMIT 50",
            vec![start],
        ),
        Page::Turn { start, end, after } => (
            "SELECT id, fields FROM daemon_logs WHERE event = ?1 AND id >= ?2 AND id <= ?3 AND id > ?4 ORDER BY id LIMIT 64",
            vec![start, end, after],
        ),
    };
    let mut statement = snapshot.prepare(sql).map_err(query("daemon_logs"))?;
    let values = std::iter::once(rusqlite::types::Value::Text(LogEvent::RoomPosted.to_string()))
        .chain(bounds.into_iter().map(rusqlite::types::Value::Integer));
    let mut rows = statement
        .query(rusqlite::params_from_iter(values))
        .map_err(query("daemon_logs"))?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(query("daemon_logs"))? {
        let id: i64 = row.get(0).map_err(query("daemon_logs"))?;
        let here = Row_::of("daemon_logs", id.to_string());
        let text: String = row.get(1).map_err(query("daemon_logs"))?;
        let mut fields: BTreeMap<String, serde_json::Value> = here.value("fields", serde_json::from_str(&text))?;
        let value = fields
            .remove("entry")
            .ok_or_else(|| here.rule("fields", "room_posted needs an entry"))?;
        entries.push((id, here.value("fields", serde_json::from_value(value))?));
    }
    Ok(entries)
}
#[cfg(test)]
mod tests;
