//! Creation of the private directories that a CLI binds its sockets in (item 7.1).

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// Creates `path` and its missing parents as directories private to their owner (mode `0700`), and accepts an
/// existing one only when it is a real directory (not a link) of the same user as `owner`.
///
/// The check after the creation also covers a directory that was there already: a link or a directory of another user
/// in the way is refused, because the CLI would then bind its sockets where another user can reach them.
///
/// # Errors
/// The I/O error of the creation or of the inspection, or an [`io::ErrorKind::AlreadyExists`] error when `path` is not
/// a directory of the owner's user.
pub(crate) async fn ensure_private_dir(path: &Path, owner: &Path) -> io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path).await?;
    let found = tokio::fs::symlink_metadata(path).await?;
    let expected = tokio::fs::metadata(owner).await?;
    if found.is_dir() && found.uid() == expected.uid() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "a socket directory is in the way: not a directory of the task's user",
    ))
}
