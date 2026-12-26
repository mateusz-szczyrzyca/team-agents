//! Isolated kernel checks for version-2 writes without removal.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_runtime::sandbox::{KernelSupport, SANDBOX_UNAVAILABLE_EXIT, SandboxMode, probe_kernel};
use serde_json::json;

/// Separate ordinary and removal-free grants without a writable ancestor.
#[derive(Debug)]
struct Places {
    /// Owns all test files until the sandbox child has exited.
    _directory: tempfile::TempDir,
    /// Directory whose contents must not be removable.
    restricted: PathBuf,
    /// Ordinary writable directory, retaining legacy permissions.
    ordinary: PathBuf,
    /// Document read by the wrapper before restriction.
    rules: PathBuf,
}

impl Places {
    /// Creates rules and existing files for one isolated process.
    fn new(mode: SandboxMode) -> io::Result<Self> {
        let directory = tempfile::tempdir()?;
        let restricted = directory.path().join("zażółć");
        let ordinary = directory.path().join("ordinary");
        for place in [&restricted, &ordinary] {
            fs::create_dir(place)?;
            fs::write(place.join("file"), "original contents")?;
            fs::create_dir(place.join("empty"))?;
        }
        let readable = match mode {
            SandboxMode::Writes => serde_json::Value::Null,
            SandboxMode::Full => json!(["/usr", "/bin", "/lib", "/lib64", "/etc", "/dev/null"]),
        };
        let value = json!({
            "version": 2, "writable": [ordinary], "writable_no_remove": [restricted],
            "readable": readable, "scopes": []
        });
        let rules = directory.path().join("rules.json");
        fs::write(&rules, serde_json::to_vec(&value).map_err(io::Error::other)?)?;
        Ok(Self {
            _directory: directory,
            restricted,
            ordinary,
            rules,
        })
    }

    /// Starts only the sandbox wrapper and a local utility, never a model CLI.
    fn run(&self, script: &str, place: &Path) -> io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["sandbox-exec", "--rules"])
            .arg(&self.rules)
            .args(["--", "/bin/sh", "-c", script, "sh"])
            .arg(place)
            .output()
    }
}

/// Requires real enforcement when supported, otherwise checks refusal to run unrestricted.
fn assert_status(output: &Output, mode: SandboxMode, expected: i32) -> bool {
    let supported = match probe_kernel() {
        KernelSupport::Landlock(caps) => caps.fs_write && (mode == SandboxMode::Writes || caps.fs_read),
        KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => false,
    };
    assert_eq!(
        output.status.code(),
        Some(if supported {
            expected
        } else {
            i32::from(SANDBOX_UNAVAILABLE_EXIT)
        }),
        "{output:?}"
    );
    supported
}

#[test]
fn writable_no_remove_allows_create_read_overwrite_and_truncate() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let places = Places::new(mode).expect("isolated rules");
        let output = places
            .run(
                r#"printf new > "$1/file" && printf created > "$1/new" && mkdir "$1/new-dir" && cat "$1/file""#,
                &places.restricted,
            )
            .expect("sandbox process");
        if assert_status(&output, mode, 0) {
            assert_eq!(fs::read(places.restricted.join("file")).expect("overwritten"), b"new");
            assert_eq!(fs::read(places.restricted.join("new")).expect("created"), b"created");
            assert!(places.restricted.join("new-dir").is_dir());
            assert_eq!(output.stdout, b"new");
        }
    }
}

#[test]
fn writable_no_remove_denies_unlink_rmdir_and_rename() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for script in [r#"rm "$1/file""#, r#"rmdir "$1/empty""#, r#"mv "$1/file" "$1/renamed""#] {
            let places = Places::new(mode).expect("isolated rules");
            let output = places.run(script, &places.restricted).expect("sandbox process");
            if assert_status(&output, mode, 1) {
                assert_eq!(
                    fs::read(places.restricted.join("file")).expect("retained file"),
                    b"original contents"
                );
                assert!(places.restricted.join("empty").is_dir());
                assert_eq!(
                    fs::read_dir(&places.restricted)
                        .expect("directory entries")
                        .collect::<io::Result<Vec<_>>>()
                        .expect("read all entries")
                        .len(),
                    2
                );
            }
        }
    }
}

#[test]
fn ordinary_writable_grants_still_allow_removal_and_rename() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        let places = Places::new(mode).expect("isolated rules");
        let output = places
            .run(
                r#"mv "$1/file" "$1/renamed" && rm "$1/renamed" && rmdir "$1/empty""#,
                &places.ordinary,
            )
            .expect("sandbox process");
        if assert_status(&output, mode, 0) {
            assert_eq!(
                fs::read_dir(&places.ordinary)
                    .expect("ordinary entries")
                    .collect::<io::Result<Vec<_>>>()
                    .expect("read all ordinary entries")
                    .len(),
                0
            );
        }
    }
}

#[test]
fn writable_no_remove_does_not_grant_execute_in_full_mode() {
    let places = Places::new(SandboxMode::Full).expect("isolated rules");
    fs::copy("/bin/true", places.restricted.join("program")).expect("copy executable");
    let output = places
        .run(r#"exec "$1/program""#, &places.restricted)
        .expect("sandbox process");
    assert_status(&output, SandboxMode::Full, 126);
}

/// Requires a removal-free grant to be refused before its child writes protected state.
fn assert_protected_no_remove_refused(mode: SandboxMode, relative: &str, alias: Option<&str>) -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = directory.path().join("home");
    let protected = home.join(relative);
    fs::create_dir_all(&protected)?;
    let grant = match alias {
        None => protected.clone(),
        Some(name) => {
            let link = directory.path().join(name);
            std::os::unix::fs::symlink(&protected, &link)?;
            link
        }
    };
    let readable = match mode {
        SandboxMode::Writes => serde_json::Value::Null,
        SandboxMode::Full => json!(["/usr", "/bin", "/lib", "/lib64", "/etc", "/dev/null"]),
    };
    let rules = directory.path().join("rules.json");
    let value = json!({
        "version": 2, "writable": [], "writable_no_remove": [grant],
        "readable": readable, "scopes": []
    });
    fs::write(&rules, serde_json::to_vec(&value).map_err(io::Error::other)?)?;
    let output = Command::new(env!("CARGO_BIN_EXE_agent"))
        .env("HOME", &home)
        .args(["sandbox-exec", "--rules"])
        .arg(&rules)
        .args(["--", "/bin/sh", "-c", r#"printf changed > "$1/marker""#, "sh"])
        .arg(&grant)
        .output()?;
    if assert_status(&output, mode, 1) {
        assert!(!protected.join("marker").exists(), "refused child must not run");
    }
    Ok(())
}

#[test]
fn writable_no_remove_refuses_protected_cli_directories_and_symlink_aliases() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for alias in [None, Some("cli-alias")] {
            assert_protected_no_remove_refused(mode, ".claude", alias).expect("isolated protected CLI grant");
        }
    }
}

#[test]
fn writable_no_remove_refuses_shared_cache_symlink_aliases() {
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        assert_protected_no_remove_refused(mode, ".cargo", Some("cache-alias")).expect("isolated shared-cache grant");
    }
}
