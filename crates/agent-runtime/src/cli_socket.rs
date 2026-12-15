//! Creation of the private directories that a CLI binds its sockets in (item 7.1).

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// Permission bits of a directory private to its owner: no access for group or others.
const PRIVATE_MODE: u32 = 0o700;

/// Mask of the permission bits that give access to users other than the owner.
const OTHER_ACCESS_MASK: u32 = 0o077;

/// Creates `root` as a directory private to its owner (mode `0700`), or accepts an existing one only when it is a real
/// directory (not a link) of the same user as `owner` with no permission for any other user.
///
/// The root is validated on its own, before anything is created below it, so that a link or a directory of another
/// user in its place is refused and nothing is created behind it.
///
/// # Errors
/// The I/O error of the creation or of the inspection, or an [`io::ErrorKind::AlreadyExists`] error when `root` is not
/// a private directory of the owner's user.
pub(crate) async fn ensure_private_root(root: &Path, owner: &Path) -> io::Result<()> {
    create_private(root).await?;
    check_private(root, owner).await
}

/// Creates `path`, a directory directly inside `root`, private to its owner (mode `0700`), after `root` has been
/// validated by [`ensure_private_root`]; an existing `path` is accepted only under the same rule.
///
/// # Errors
/// The errors of [`ensure_private_root`], or the I/O error of the creation or the inspection of `path`, or an
/// [`io::ErrorKind::AlreadyExists`] error when `path` is not a private directory of the owner's user.
pub(crate) async fn ensure_private_leaf(path: &Path, root: &Path, owner: &Path) -> io::Result<()> {
    ensure_private_root(root, owner).await?;
    create_private(path).await?;
    check_private(path, owner).await
}

/// Creates the directory `path` with mode `0700` and no missing parents. An existing `path` is not an error here: the
/// check of [`check_private`] decides whether it may be used.
async fn create_private(path: &Path) -> io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.mode(PRIVATE_MODE);
    match builder.create(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Accepts `path` only when it is a real directory (its link status is not followed), owned by the user of `owner`,
/// and with no permission for other users.
async fn check_private(path: &Path, owner: &Path) -> io::Result<()> {
    let found = tokio::fs::symlink_metadata(path).await?;
    let expected = tokio::fs::metadata(owner).await?;
    if found.is_dir() && found.uid() == expected.uid() && found.mode() & OTHER_ACCESS_MASK == 0 {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "a socket directory is in the way: not a private directory of the task's user",
    ))
}

#[cfg(test)]
mod tests;
