//! What the daemon remembers of git between two looks: results that depend only on commits, which never change, kept
//! in memory so that a look at an unchanged pull request runs no git command again.
//!
//! Nothing here is saved: after a restart of the daemon every result is computed once again. A failed git call is never
//! stored, so the next look tries it again.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

/// How many entries each map of [`GitMemo`] holds. One entry is kept per open pull request and pair of commits (its base
/// and its head); a daemon has far fewer open pull requests than this, and an entry of a head that moved on is never
/// asked for again, so dropping the oldest entry first only drops results nobody needs.
#[expect(dead_code, reason = "used by the maps of items 2.1 and 3.1")]
pub(crate) const MEMO_CAPACITY: usize = 256;

/// A map from a key to a value that holds at most `capacity` keys, dropping the oldest inserted one first.
///
/// The lock is held only inside [`Memo::get`] and [`Memo::insert`], never across an `.await`: a caller gets, computes
/// outside on a miss, then inserts.
#[derive(Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "used by the maps of items 2.1 and 3.1"))]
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

#[cfg_attr(not(test), expect(dead_code, reason = "used by the maps of items 2.1 and 3.1"))]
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
    pub(crate) fn get(&self, _key: &K) -> Option<V> {
        None
    }

    /// Holds `value` for `key`. A key already held gets the new value and keeps its place in the order; a new key, when
    /// `capacity` keys are held, first drops the oldest inserted one.
    pub(crate) fn insert(&self, _key: K, _value: V) {}
}

/// The git results the daemon remembers, one [`Memo`] of at most [`MEMO_CAPACITY`] entries for each kind of result.
#[derive(Debug, Default)]
pub(crate) struct GitMemo {}
