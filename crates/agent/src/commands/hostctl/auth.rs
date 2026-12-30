//! Authenticate the shared host socket without trusting caller-supplied attribution.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::ids::SupervisorName;
use agent_core::protocol::{ControlToken, host_token};
use agent_runtime::control_tokens::TokenError;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;

/// Persistent recovery authority, deliberately outside the mounted supervisor directories.
pub(super) const HOST_TOKEN: &str = "hostctl.token";
/// Bound private credential reads, including malformed files.
const TOKEN_LIMIT: u64 = 4096;

/// Authentication errors never include credential contents or caller-supplied identity.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AuthError {
    /// A credential or configuration could not be loaded safely.
    #[error("cannot load hostctl authentication files")]
    Read(#[from] io::Error),
    /// A configuration cannot establish whether tokenless access is allowed: `agents.toml` or one of its rules files
    /// does not load, read the way the daemon reads them.
    #[error("invalid hostctl authentication configuration")]
    Config(#[from] SettingsError),
    /// Host credential creation failed.
    #[error("cannot generate hostctl recovery credential")]
    Generate(#[from] TokenError),
    /// No current authority authenticated this request.
    #[error("hostctl requires a valid credential")]
    Denied,
}

/// Only an authenticated supervisor receives canonical room attribution.
pub(super) enum Identity {
    /// A configured supervisor with its current private credential.
    Supervisor(SupervisorName),
    /// Host recovery authority, or legacy access on a home without supervisors.
    Host,
}

/// Read a bounded regular private file without following its final symlink or blocking on a FIFO.
pub(super) fn private_token(path: &Path) -> Result<Option<ControlToken>, AuthError> {
    let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
        .bits()
        .cast_signed();
    let file = match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
        return Err(AuthError::Denied);
    }
    let mut text = String::new();
    file.take(TOKEN_LIMIT + 1).read_to_string(&mut text)?;
    let length = u64::try_from(text.len()).map_err(|_overflow| AuthError::Denied)?;
    if text.is_empty() || length > TOKEN_LIMIT || text.chars().any(char::is_whitespace) {
        return Err(AuthError::Denied);
    }
    Ok(Some(ControlToken::new(text)))
}

/// Create the persistent host credential only after the caller has bound its exclusive socket.
pub(super) fn prepare(home: &Path) -> Result<(), AuthError> {
    let path = home.join(HOST_TOKEN);
    if let Some(token) = private_token(&path)? {
        return if host_token::match_len(token.expose()) == Some(token.expose().len()) {
            Ok(())
        } else {
            Err(AuthError::Denied)
        };
    }
    let random = crate::control_tokens::generate()?;
    let token = format!("{}{}", host_token::PREFIX, random.expose());
    let mut file = tempfile::NamedTempFile::new_in(home)?;
    file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(token.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    fs::File::open(home)?.sync_all()?;
    Ok(())
}

/// Authenticate against fresh configuration and credentials; failed loads always fail closed.
pub(super) fn authenticate(home: &Path, presented: Option<&ControlToken>) -> Result<Identity, AuthError> {
    // agents.toml with its rules files, as the daemon reads them: project keys moved into rules/<project>.toml complete
    // the configuration (a home without agents.toml has none). The loader bounds the size of every file it reads.
    let root = home
        .to_str()
        .and_then(|text| AbsolutePath::from_str(text).ok())
        .ok_or(AuthError::Denied)?;
    let config = Settings::load_home_config_sync(&Home::new(&root))?;
    let root = home.join("supervisors");
    let directory_present = match fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.is_dir() => true,
        Ok(_) => return Err(AuthError::Denied),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let mut supervisor = None;
    if let Some(config) = &config {
        for name in config.supervisors().keys() {
            if let Some(token) = private_token(&root.join(name.as_str()).join("token"))?
                && presented.is_some_and(|presented| token.authenticates(presented))
            {
                // Ambiguous credentials never choose an arbitrary supervisor identity.
                if supervisor.replace(name.clone()).is_some() {
                    return Err(AuthError::Denied);
                }
            }
        }
    }
    let host = private_token(&home.join(HOST_TOKEN))?.ok_or(AuthError::Denied)?;
    if host_token::match_len(host.expose()) != Some(host.expose().len()) {
        return Err(AuthError::Denied);
    }
    if let Some(name) = supervisor {
        return Ok(Identity::Supervisor(name));
    }
    if presented.is_some_and(|presented| host.authenticates(presented)) {
        return Ok(Identity::Host);
    }
    let configured = config.as_ref().is_some_and(|config| !config.supervisors().is_empty());
    if presented.is_none() && !configured && !directory_present {
        Ok(Identity::Host)
    } else {
        Err(AuthError::Denied)
    }
}

#[cfg(test)]
mod tests;
