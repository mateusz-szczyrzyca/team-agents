//! No test daemon of this crate depends on how full the machine's temporary directory is (#644, #723).
//!
//! A test daemon that measures the real disk refuses its runs when `/tmp` has less than the default
//! `[disk] min_free_gb` free, and the gate then fails whatever the code under test does. In-process owners
//! take the rig's fake free space; process tests lower the minimum in their `agents.toml`.

use std::path::{Path, PathBuf};

/// The `.rs` files directly in `dir`, sorted so that a failure lists them in a stable order; an unreadable
/// directory or entry is an error, so that a test never passes on an empty list.
fn sources(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

#[test]
fn in_process_test_owners_take_the_fake_free_space_of_their_rig() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/daemon/owner/rounds/tests");
    let measuring: Vec<PathBuf> = sources(&dir)
        .unwrap()
        .into_iter()
        .filter(|path| {
            std::fs::read_to_string(path)
                .unwrap()
                .contains("SharedFreeSpace::system()")
        })
        .collect();
    assert!(
        measuring.is_empty(),
        "test owners measure the machine's disk: {measuring:?}"
    );
}

#[test]
fn process_tests_that_start_a_daemon_lower_its_disk_minimum() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let measuring: Vec<PathBuf> = sources(&dir)
        .unwrap()
        .into_iter()
        .filter(|path| {
            let text = std::fs::read_to_string(path).unwrap();
            let starts_a_daemon = text.contains(".arg(\"daemon\")") || text.contains("[\"daemon\"");
            let writes_a_config = text.contains("[tiers]");
            starts_a_daemon && writes_a_config && !text.contains("min_free_gb = 0")
        })
        .collect();
    assert!(
        measuring.is_empty(),
        "process tests start a daemon with the default disk minimum: {measuring:?}"
    );
}
