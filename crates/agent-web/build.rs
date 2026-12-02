//! Reads the version of the `agent` crate from its manifest and hands it to the build as `AGENT_CRATE_VERSION`. The
//! `agent` crate depends on this one, so its version cannot come from a dependency; the `/info` page shows it as the
//! version of the daemon's crate in this build.

use std::io::{self, Write};
use std::path::PathBuf;

/// The manifest of the `agent` crate, relative to this crate's directory.
const AGENT_MANIFEST: &str = "../agent/Cargo.toml";

/// The prefix of the line of a manifest that holds the version of its package.
const VERSION_PREFIX: &str = "version = \"";

fn main() -> io::Result<()> {
    let directory = std::env::var("CARGO_MANIFEST_DIR").map_err(io::Error::other)?;
    let manifest = PathBuf::from(directory).join(AGENT_MANIFEST);
    let text = std::fs::read_to_string(&manifest)?;
    let version = text
        .lines()
        .find_map(|line| line.strip_prefix(VERSION_PREFIX))
        .and_then(|rest| rest.strip_suffix('"'))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} has no line `version = \"...\"`", manifest.display()),
            )
        })?;
    let mut out = io::stdout();
    writeln!(out, "cargo:rerun-if-changed={AGENT_MANIFEST}")?;
    writeln!(out, "cargo:rustc-env=AGENT_CRATE_VERSION={version}")?;
    Ok(())
}
