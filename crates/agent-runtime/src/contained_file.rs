//! Bounded regular-file reads without following path symlinks.

use std::io::{self, Read};
use std::path::{Component, Path};

/// Reads a regular file after pinning every containing directory.
///
/// # Errors
/// Returns the filesystem error, or invalid input for non-ordinary path components,
/// special files, and files larger than one mebibyte.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags, open, openat};

    const LIMIT: usize = 1 << 20;
    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the plan path must have ordinary directory components",
        )
    };
    let parent = path.parent().ok_or_else(invalid)?;
    let name = path.file_name().ok_or_else(invalid)?;
    let mut directory = open(if path.is_absolute() { "/" } else { "." }, DIRECTORY, Mode::empty())?;
    for component in parent.components() {
        match component {
            Component::Normal(name) => directory = openat(&directory, name, DIRECTORY, Mode::empty())?,
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => return Err(invalid()),
        }
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = std::fs::File::from(openat(&directory, name, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the plan must be a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the plan exceeds one mebibyte",
        ));
    }
    Ok(bytes)
}
