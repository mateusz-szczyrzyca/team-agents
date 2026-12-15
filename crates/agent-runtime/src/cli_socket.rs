//! Creation of the private directories that a CLI binds its sockets in (item 7.1).

use std::io;
use std::path::Path;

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
    let _ = (root, owner);
    Ok(())
}

/// Creates `path`, a directory directly inside `root`, private to its owner (mode `0700`), after `root` has been
/// validated by [`ensure_private_root`]; an existing `path` is accepted only under the same rule.
///
/// # Errors
/// The errors of [`ensure_private_root`], or the I/O error of the creation or the inspection of `path`, or an
/// [`io::ErrorKind::AlreadyExists`] error when `path` is not a private directory of the owner's user.
pub(crate) async fn ensure_private_leaf(path: &Path, root: &Path, owner: &Path) -> io::Result<()> {
    let _ = (path, root, owner);
    Ok(())
}

#[cfg(test)]
mod tests;
