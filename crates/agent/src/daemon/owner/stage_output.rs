//! Reading the last lines of a failed stage check's log, for the findings and refusals that quote them.

#[cfg(test)]
mod tests;

use std::path::Path;

/// How many bytes from the end of a failed check's log its finding or refusal reads.
const STAGE_LOG_TAIL_BYTES: u64 = 64 * 1024;

/// How many of the newest lines of a failed check's log the finding or refusal shows.
const STAGE_LOG_TAIL_LINES: usize = 30;

/// How many characters of one line of a failed check's log it keeps. The stage question record stores every finding as
/// JSON, where a control byte takes six bytes: a longer line would let a few checks outgrow the file limit.
const STAGE_LOG_LINE_CHARS: usize = 128;

/// Makes one line of a check's output safe to keep in a finding or refusal: a control character other than a tab
/// becomes U+FFFD, and a line longer than [`STAGE_LOG_LINE_CHARS`] is cut and marked.
fn bounded_line(line: &str) -> String {
    let mut kept: String = line
        .chars()
        .map(|c| if c.is_control() && c != '\t' { '\u{FFFD}' } else { c })
        .take(STAGE_LOG_LINE_CHARS)
        .collect();
    if line.chars().count() > STAGE_LOG_LINE_CHARS {
        kept.push_str(" (line cut)");
    }
    kept
}

/// Opens the log at `path` for reading only when it is a regular file of its own. The log lies in the run's writable
/// task directory, so the run could put in its place a symlink or a hard link to a file the daemon may read (its
/// secrets) or a FIFO that would block the open (#1152): the open does not follow a symlink and does not wait, and
/// anything but a regular file with one link is refused with `InvalidInput`.
async fn open_own_log(path: &Path) -> std::io::Result<(tokio::fs::File, u64)> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::fs::MetadataExt as _;
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let flags = i32::try_from(flags.bits()).map_err(Error::other)?;
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .await?;
    let meta = file.metadata().await?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "a stage log is not a regular file of its own",
        ));
    }
    Ok((file, meta.len()))
}

/// Reads at most the last [`STAGE_LOG_TAIL_LINES`] lines of the log at `path`, from at most its last
/// [`STAGE_LOG_TAIL_BYTES`] bytes; a cut start is marked. The log must be a regular file of its own
/// ([`open_own_log`]).
pub(in crate::daemon::owner) async fn read_log_tail(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, SeekFrom};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let (mut file, len) = open_own_log(path).await?;
    let read_len = len.min(STAGE_LOG_TAIL_BYTES);
    let size = usize::try_from(read_len).map_err(Error::other)?;
    let offset = i64::try_from(read_len).map_err(Error::other)?;
    file.seek(SeekFrom::End(-offset)).await?;
    let mut bytes = vec![0; size];
    file.read_exact(&mut bytes).await?;
    let truncated = read_len < len;
    // A cut start can fall inside a multi-byte character; a newline byte never does, so the partial first line is
    // dropped at the first newline before the bytes are decoded.
    let whole: &[u8] = if truncated {
        let empty: &[u8] = &[];
        // No newline at all: the whole read is one partial line, so nothing is left to show.
        bytes
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(empty, |at| bytes.get(at + 1..).unwrap_or(empty))
    } else {
        &bytes
    };
    // A byte that is not UTF-8 becomes U+FFFD: the fixer still gets the lines, which a strict decode would drop.
    let body = String::from_utf8_lossy(whole);
    let mut lines: Vec<String> = body
        .lines()
        .rev()
        .take(STAGE_LOG_TAIL_LINES)
        .map(bounded_line)
        .collect();
    lines.reverse();
    if truncated {
        lines.insert(0, "(earlier log lines omitted)".to_owned());
    }
    Ok(lines.join("\n"))
}
