//! Who a tailnet address is: the name and the tags of its device, asked of the local tailscaled.
//!
//! `tailscale serve` gives the dashboard no login for a tagged device, only its tailnet address in `X-Forwarded-For`.
//! The local API of tailscaled (`/localapi/v0/whois`, what `tailscale whois` asks) names the device of that address;
//! any local user may read it.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The socket of the local tailscaled on Linux.
pub(crate) const SOCKET: &str = "/var/run/tailscale/tailscaled.sock";

/// The longest answer of tailscaled that is read, in bytes; a whois answer is about one kilobyte.
const MAX_REPLY_BYTES: u64 = 1 << 20;

/// How long one question to tailscaled may take.
const TIMEOUT: Duration = Duration::from_secs(3);

/// The device behind a tailnet address, as tailscaled names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Device {
    /// The device's short name, lowercase, such as `laptop`.
    pub(crate) name: String,
    /// The device's tags, lowercase, such as `tag:trusted`; empty for a device of a user.
    pub(crate) tags: Vec<String>,
}

/// Why the device of an address is not known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WhoisError {
    /// The socket of tailscaled cannot be reached, written or read.
    #[error("cannot ask tailscaled at {}: {source}", path.display())]
    Io {
        /// The socket asked.
        path: PathBuf,
        /// What failed.
        source: std::io::Error,
    },
    /// Tailscaled did not answer in time.
    #[error("tailscaled did not answer within {} s", TIMEOUT.as_secs())]
    Timeout,
    /// Tailscaled answered with another status than 200, such as an address it does not know.
    #[error("tailscaled answered {0}")]
    Status(String),
    /// The answer is not an HTTP answer with a JSON body.
    #[error("the answer of tailscaled cannot be read: {0}")]
    Reply(String),
}

/// The device of `address`, asked of the tailscaled listening on `socket`.
///
/// # Errors
/// [`WhoisError`] when tailscaled cannot be asked, does not know the address or answers what cannot be read.
pub(crate) async fn whois(socket: &Path, address: IpAddr) -> Result<Device, WhoisError> {
    tokio::time::timeout(TIMEOUT, ask(socket, address))
        .await
        .map_err(|_elapsed| WhoisError::Timeout)?
}

/// One HTTP/1.0 question over the socket: tailscaled answers it whole and closes the connection.
async fn ask(socket: &Path, address: IpAddr) -> Result<Device, WhoisError> {
    let io = |source| WhoisError::Io {
        path: socket.to_path_buf(),
        source,
    };
    let mut stream = tokio::net::UnixStream::connect(socket).await.map_err(io)?;
    let request = format!("GET /localapi/v0/whois?addr={address} HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n");
    stream.write_all(request.as_bytes()).await.map_err(io)?;
    let mut reply = Vec::new();
    (&mut stream)
        .take(MAX_REPLY_BYTES + 1)
        .read_to_end(&mut reply)
        .await
        .map_err(io)?;
    if reply.len() as u64 > MAX_REPLY_BYTES {
        return Err(WhoisError::Reply(format!("it is longer than {MAX_REPLY_BYTES} bytes")));
    }
    device_of(&reply)
}

/// The device named by `reply`, a whole HTTP answer of tailscaled's whois.
///
/// # Errors
/// [`WhoisError::Status`] for an answer other than 200, [`WhoisError::Reply`] for one that cannot be read.
pub(crate) fn device_of(reply: &[u8]) -> Result<Device, WhoisError> {
    let text = std::str::from_utf8(reply).map_err(|error| WhoisError::Reply(error.to_string()))?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| WhoisError::Reply("it has no end of its headers".to_owned()))?;
    let status = head.lines().next().unwrap_or_default();
    if status.split_whitespace().nth(1) != Some("200") {
        return Err(WhoisError::Status(status.to_owned()));
    }
    let value: serde_json::Value = serde_json::from_str(body).map_err(|error| WhoisError::Reply(error.to_string()))?;
    let node = value.get("Node");
    let field = |key: &str| node.and_then(|node| node.get(key));
    let tags = field("Tags")
        .and_then(serde_json::Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_lowercase)
                .collect()
        })
        .unwrap_or_default();
    let name = field("ComputedName")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            field("Name")
                .and_then(serde_json::Value::as_str)
                .and_then(|name| name.split('.').next())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or("device")
        .to_lowercase();
    Ok(Device { name, tags })
}

#[cfg(test)]
pub(crate) mod tests;
