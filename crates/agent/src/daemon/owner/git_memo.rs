//! What the daemon remembers of git between two looks: results that depend only on commits, which never change, kept
//! in memory so that a look at an unchanged pull request runs no git command again.
//!
//! Nothing here is saved: after a restart of the daemon every result is computed once again. A failed git call is never
//! stored, so the next look tries it again.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use agent_core::config::RepoName;
use agent_core::state::CommitId;
use agent_runtime::git::RoundGitFacts;

/// How many entries each map of [`GitMemo`] holds. One entry is kept per open pull request and pair of commits (its base
/// and its head); a daemon has far fewer open pull requests than this, and an entry of a head that moved on is never
/// asked for again, so dropping the oldest entry first only drops results nobody needs.
pub(crate) const MEMO_CAPACITY: usize = 256;

/// A map from a key to a value that holds at most `capacity` keys, dropping the oldest inserted one first.
///
/// The lock is held only inside [`Memo::get`] and [`Memo::insert`], never across an `.await`: a caller gets, computes
/// outside on a miss, then inserts.
#[derive(Debug)]
pub(crate) struct Memo<K: Ord + Clone, V: Clone> {
    /// The entries and the order they were inserted in.
    entries: Mutex<Entries<K, V>>,
    /// The most keys held at once.
    capacity: usize,
}

/// The entries of a [`Memo`]: every key of `values` is in `order` once, oldest first.
#[derive(Debug)]
struct Entries<K, V> {
    /// The values, by key.
    values: BTreeMap<K, V>,
    /// The keys in the order of their first insertion, oldest first.
    order: VecDeque<K>,
}

impl<K: Ord + Clone, V: Clone> Memo<K, V> {
    /// An empty memo that holds at most `capacity` keys.
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(Entries {
                values: BTreeMap::new(),
                order: VecDeque::new(),
            }),
            capacity,
        }
    }

    /// A copy of the value held for `key`; `None` when it is not held.
    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.entries().values.get(key).cloned()
    }

    /// Holds `value` for `key`. A key already held gets the new value and keeps its place in the order; a new key, when
    /// `capacity` keys are held, first drops the oldest inserted one.
    pub(crate) fn insert(&self, key: K, value: V) {
        let mut entries = self.entries();
        if let Some(held) = entries.values.get_mut(&key) {
            *held = value;
            return;
        }
        if entries.values.len() >= self.capacity {
            let Some(oldest) = entries.order.pop_front() else {
                // Nothing is held at capacity: a memo of capacity zero keeps nothing.
                return;
            };
            entries.values.remove(&oldest);
        }
        entries.order.push_back(key.clone());
        entries.values.insert(key, value);
    }

    /// The entries, locked until the guard is dropped.
    fn entries(&self) -> MutexGuard<'_, Entries<K, V>> {
        // A poisoned lock is taken as it is: the map is only a cache, and at worst a value is computed once again.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K: Ord + Clone, V: Clone> Default for Memo<K, V> {
    /// An empty memo of [`MEMO_CAPACITY`] keys.
    fn default() -> Self {
        Self::new(MEMO_CAPACITY)
    }
}

/// The key of [`GitMemo::sizes`]: repository, base tip, head, the configured test path patterns and the configured
/// size-exclude patterns, each in their order: the patterns change what is counted, so they are part of the key.
pub(crate) type SizeKey = (RepoName, CommitId, CommitId, Vec<String>, Vec<String>);

/// The git results the daemon remembers, one [`Memo`] of at most [`MEMO_CAPACITY`] entries for each kind of result.
#[derive(Debug, Default)]
pub(crate) struct GitMemo {
    /// The merge base of a head with the base branch, by repository, tip of the base branch and head.
    pub(crate) merge_bases: Memo<(RepoName, CommitId, CommitId), CommitId>,
    /// What git says of a round, by repository, merge base and head.
    pub(crate) round_facts: Memo<(RepoName, CommitId, CommitId), RoundGitFacts>,
    /// The size of a pull request in lines outside tests, by [`SizeKey`].
    pub(crate) sizes: Memo<SizeKey, usize>,
    /// The URL of the `origin` remote, by repository: the daemon treats it as fixed while it runs, as it does the
    /// client of GitHub it builds from it.
    pub(crate) origins: Memo<RepoName, String>,
    /// The paths of the files of a commit's tree, by repository and commit.
    pub(crate) trees: Memo<(RepoName, CommitId), HashSet<String>>,
}
