//! The facts of the host for `agent hostctl host`: load, CPU, memory, disk and the services.
//!
//! It reuses the readers of [`crate::debug::machine`], from an injectable procfs root, an injectable
//! statvfs provider and an injectable sample window, so that tests read a fake procfs and never the
//! real machine's numbers.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_core::hostctl::{CpuFacts, DiskFacts, LoadFacts, MemoryFacts};

use crate::debug::machine::StatvfsProvider;

/// A reader of the RED commit that returns a wrong value: the GREEN commit replaces it and its text.
fn stub() -> String {
    "the host facts reader is not written yet".to_owned()
}

/// The load averages of the host, from `loadavg`, and its CPU count.
///
/// # Errors
/// When `loadavg` cannot be read or parsed: the reason is one line for the report.
pub(crate) async fn load_facts(procfs: &Path) -> Result<LoadFacts, String> {
    Err(stub())
}

/// The memory and swap of the host in GiB, from `meminfo`.
///
/// # Errors
/// When `meminfo` cannot be read, lacks a needed field or has a value that is not a count.
pub(crate) async fn memory_facts(procfs: &Path) -> Result<MemoryFacts, String> {
    Err(stub())
}

/// The filesystem that holds the agent home, from the statvfs provider: free and total in GiB, and
/// how much of it is in use.
///
/// # Errors
/// When the provider fails or the filesystem has no usable block size.
pub(crate) async fn disk_facts(
    home: &Path,
    provider: Arc<dyn StatvfsProvider>,
) -> Result<DiskFacts, String> {
    Err(stub())
}

/// The CPU split over one sample window, from two reads of `stat` window apart: work and stolen
/// time against idle and disk waits, and the processes blocked on disk at the end of the window.
///
/// `wait` is what the reader does between the two reads; the real reader sleeps the window, a test
/// rewrites its fake's `stat` there.
///
/// # Errors
/// When `stat` cannot be read twice, or its numbers are not unsigned counts.
pub(crate) async fn cpu_split(
    procfs: &Path,
    window: Duration,
    wait: impl FnOnce(Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) -> Result<CpuFacts, String> {
    Err(stub())
}

#[cfg(test)]
mod tests;
