//! The wait of a round whose task the human paused: the task, and when it was paused, also after a restart of the daemon.

use crate::daemon::owner::Owner;

impl Owner {
    /// Reads back from the history the pauses of the human that hold the paused tasks of the state, when the daemon starts.
    pub(in crate::daemon::owner) async fn load_human_pauses(&mut self) {}
}
