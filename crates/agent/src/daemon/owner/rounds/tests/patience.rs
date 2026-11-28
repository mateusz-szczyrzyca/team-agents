//! The bound of a wait of the rig: a wait fails when the daemon has shown no progress for its idle time, or when it
//! has gone on past a ceiling — never because a fixed number of seconds passed while the daemon was still working,
//! which is what happens to a slow machine under the load of two test teams.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// The longest any wait of the rig goes on, however much progress the daemon makes: a daemon that writes forever
/// without reaching the state is a bug, and the test must end.
pub(super) const CEILING: Duration = Duration::from_secs(600);

/// When a wait gives up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Patience {
    /// How long the daemon may show no progress before the wait fails.
    pub(super) idle: Duration,
    /// How long the wait may last in all, progress or not.
    pub(super) ceiling: Duration,
}

/// Why a wait gave up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Expiry {
    /// The daemon showed no progress for `idle`.
    NoProgress,
    /// The wait went on for the whole `ceiling`.
    Ceiling,
}

impl Patience {
    /// The patience of a wait that tolerates `idle` without progress and gives up at the common [`CEILING`].
    pub(super) const fn idle(idle: Duration) -> Self {
        Self { idle, ceiling: CEILING }
    }

    /// Why a wait begun at `started`, whose daemon last showed progress at `last_progress`, has to give up at `now`;
    /// `None` while it may go on. The ceiling is told first: it is the bound that no progress renews.
    pub(super) fn expired(&self, started: Instant, last_progress: Instant, now: Instant) -> Option<Expiry> {
        if now.saturating_duration_since(started) >= self.ceiling {
            Some(Expiry::Ceiling)
        } else if now.saturating_duration_since(last_progress) >= self.idle {
            Some(Expiry::NoProgress)
        } else {
            None
        }
    }
}

impl Expiry {
    /// The words a timeout message adds to say why the wait gave up.
    pub(super) fn describe(self, patience: &Patience) -> String {
        match self {
            Self::NoProgress => format!("no progress for {} s", patience.idle.as_secs()),
            Self::Ceiling => format!("past the ceiling of {} s", patience.ceiling.as_secs()),
        }
    }
}

/// What one watched file looked like at a poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Look {
    /// The length in bytes; 0 for a file that does not exist.
    length: u64,
    /// The modification time; `None` for a file that does not exist.
    modified: Option<SystemTime>,
}

/// The files whose change shows that the daemon is working, and the last time one of them changed.
#[derive(Debug)]
pub(super) struct Watch {
    /// The files, with their look at the last poll.
    files: Vec<(PathBuf, Look)>,
    /// When a look last differed from the one before, or when the watch began.
    last_progress: Instant,
}

impl Watch {
    /// Begins watching `files` at `now`; their present look is the baseline, not progress.
    pub(super) fn new(files: Vec<PathBuf>, now: Instant) -> Self {
        let files = files
            .into_iter()
            .map(|path| {
                let look = look_at(&path);
                (path, look)
            })
            .collect();
        Self {
            files,
            last_progress: now,
        }
    }

    /// Looks at the files at `now` and returns when the daemon last showed progress.
    pub(super) fn poll(&mut self, now: Instant) -> Instant {
        let mut changed = false;
        for (path, before) in &mut self.files {
            let now_look = look_at(path);
            if now_look != *before {
                *before = now_look;
                changed = true;
            }
        }
        if changed {
            self.last_progress = now;
        }
        self.last_progress
    }
}

/// One wait in progress: its patience, its start and the files it watches.
#[derive(Debug)]
pub(super) struct Wait {
    /// When the wait gives up.
    patience: Patience,
    /// When the wait began.
    started: Instant,
    /// The files of the daemon whose change renews the idle time.
    watch: Watch,
}

impl Wait {
    /// Begins a wait now that watches `files`.
    pub(super) fn begin(patience: Patience, files: Vec<PathBuf>) -> Self {
        let started = Instant::now();
        Self {
            patience,
            started,
            watch: Watch::new(files, started),
        }
    }

    /// Looks at the files and, when the wait has to give up, says why in the words a timeout message adds.
    pub(super) fn expired(&mut self) -> Option<String> {
        let now = Instant::now();
        let last_progress = self.watch.poll(now);
        self.patience
            .expired(self.started, last_progress, now)
            .map(|expiry| expiry.describe(&self.patience))
    }
}

/// The look of the file at `path`; a missing file is empty, any other failure is a broken test.
fn look_at(path: &std::path::Path) -> Look {
    match std::fs::metadata(path) {
        Ok(metadata) => Look {
            length: metadata.len(),
            modified: Some(metadata.modified().unwrap()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Look {
            length: 0,
            modified: None,
        },
        Err(error) => panic!("cannot look at {}: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The instant `seconds` after `origin`: the tests run on fake times and never sleep.
    fn at(origin: Instant, seconds: u64) -> Instant {
        origin + Duration::from_secs(seconds)
    }

    const PATIENCE: Patience = Patience::idle(Duration::from_secs(60));

    // Rule: a wait whose daemon showed no progress for the idle time has expired, one second before it has not.
    #[test]
    fn patience_expires_after_idle_without_progress() {
        let origin = Instant::now();

        assert_eq!(PATIENCE.expired(origin, origin, at(origin, 59)), None);
        assert_eq!(
            PATIENCE.expired(origin, origin, at(origin, 60)),
            Some(Expiry::NoProgress)
        );
    }

    // Rule: progress renews the idle time: the bound counts from the last progress, not from the start.
    #[test]
    fn patience_is_renewed_by_progress() {
        let origin = Instant::now();
        let progress = at(origin, 100);

        assert_eq!(PATIENCE.expired(origin, progress, at(origin, 159)), None);
        assert_eq!(
            PATIENCE.expired(origin, progress, at(origin, 160)),
            Some(Expiry::NoProgress)
        );
    }

    // Rule: progress does not renew the ceiling: a wait that has lasted 600 s expires with fresh progress.
    #[test]
    fn patience_expires_at_the_ceiling_despite_progress() {
        let origin = Instant::now();

        assert_eq!(PATIENCE.expired(origin, at(origin, 599), at(origin, 599)), None);
        assert_eq!(
            PATIENCE.expired(origin, at(origin, 599), at(origin, 600)),
            Some(Expiry::Ceiling)
        );
    }

    // Rule: a file that does not exist counts as empty, so its creation is progress, and a poll with no change is not.
    #[test]
    fn a_missing_file_then_created_is_progress() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.db-wal");
        let origin = Instant::now();
        let mut watch = Watch::new(vec![file.clone()], origin);

        assert_eq!(
            watch.poll(at(origin, 5)),
            origin,
            "an unchanged missing file is no progress"
        );

        std::fs::write(&file, b"").unwrap();

        assert_eq!(watch.poll(at(origin, 10)), at(origin, 10), "the file appeared");
        assert_eq!(watch.poll(at(origin, 15)), at(origin, 10), "nothing changed since");
    }

    /// Writes `bytes` to `file` and sets its modification time to `modified`, so that a test decides what changes.
    fn write_at(file: &std::path::Path, bytes: &[u8], modified: SystemTime) {
        std::fs::write(file, bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    // Rule: a file that grows or shrinks with its modification time unchanged is progress, and a poll after it is not.
    #[test]
    fn a_change_of_the_length_alone_is_progress() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        write_at(&file, b"ab", modified);
        let origin = Instant::now();
        let mut watch = Watch::new(vec![file.clone()], origin);

        write_at(&file, b"abcd", modified);
        assert_eq!(watch.poll(at(origin, 5)), at(origin, 5), "the file grew");
        assert_eq!(watch.poll(at(origin, 10)), at(origin, 5), "nothing changed since");

        write_at(&file, b"a", modified);
        assert_eq!(watch.poll(at(origin, 15)), at(origin, 15), "the file shrank");
    }

    // Rule: a file whose modification time changes with its length unchanged is progress, and a poll after it is not.
    #[test]
    fn a_change_of_the_modification_time_alone_is_progress() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.db");
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        write_at(&file, b"ab", modified);
        let origin = Instant::now();
        let mut watch = Watch::new(vec![file.clone()], origin);

        assert_eq!(watch.poll(at(origin, 5)), origin, "an unchanged file is no progress");

        write_at(&file, b"cd", modified + Duration::from_secs(1));
        assert_eq!(watch.poll(at(origin, 10)), at(origin, 10), "the file was touched");
        assert_eq!(watch.poll(at(origin, 15)), at(origin, 10), "nothing changed since");
    }
}
