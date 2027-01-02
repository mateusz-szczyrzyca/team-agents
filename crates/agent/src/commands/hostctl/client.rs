//! Credential-aware model and human clients, retaining the tokenless host compatibility path.
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::hostctl::{HostRequest, RestartMode};
use agent_core::protocol::ControlToken;

use super::{HostctlError, HostctlVerb, auth, notify, read_config, serve, status};

/// Read the supervisor's current private credential, without falling back to host authority.
pub(crate) fn supervisor_token(directory: &Path) -> Result<ControlToken, HostctlError> {
    Ok(auth::private_token(&directory.join("token"))?.ok_or(auth::AuthError::Denied)?)
}

/// Use the host socket when credentials exist; old hosts without them retain direct status reporting. A human's
/// status invocation always asks the daemon directly, while a supervisor's status goes through the audited service.
/// The `from` of a host request the client sends for the human or supervisor who runs it.
const HOST_FROM: &str = "human";

/// How long a host request waits for the service's answer: the service gathers for a second and shows for `systemctl`.
const HOST_ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Use the host socket when credentials exist; old hosts without them retain direct status reporting. A human's
/// status invocation always asks the daemon directly, while a supervisor's status goes through the audited service.
pub(super) fn execute(verb: &HostctlVerb, out: &mut impl Write) -> Option<Result<ExitCode, HostctlError>> {
    let path = match verb {
        HostctlVerb::Status(args) => &args.config,
        HostctlVerb::Notify(args) => &args.config,
        HostctlVerb::Restart(args) => &args.config,
        HostctlVerb::Rebuild(args) => &args.config,
        HostctlVerb::Host(args) => &args.config,
        HostctlVerb::Serve { .. } => return None,
    };
    let supervisor_directory = std::env::var_os("AGENT_SUPERVISOR_DIR");
    if matches!(verb, HostctlVerb::Status(_)) && supervisor_directory.is_none() {
        return None;
    }
    let mut run = || -> Result<Option<ExitCode>, HostctlError> {
        let config = read_config(path)?;
        let token = if let Some(directory) = &supervisor_directory {
            Some(supervisor_token(Path::new(directory))?)
        } else {
            auth::private_token(&config.agents_home().join(auth::HOST_TOKEN))?
        };
        let Some(token) = token else { return Ok(None) };
        let (request, socket, within) = match verb {
            HostctlVerb::Status(_) => (
                HostRequest::Status {
                    from: status::STATUS_FROM.to_owned(),
                },
                config.socket(),
                status::STATUS_ANSWER_TIMEOUT,
            ),
            HostctlVerb::Notify(args) => (
                HostRequest::Notify {
                    from: notify::FROM.to_owned(),
                    title: args.title.clone(),
                    text: args.text.clone(),
                },
                args.socket.as_deref().unwrap_or_else(|| config.socket()),
                notify::ANSWER_TIMEOUT,
            ),
            HostctlVerb::Restart(args) => (
                HostRequest::Restart {
                    from: serve::restart::FROM.to_owned(),
                    mode: if args.force {
                        RestartMode::Force
                    } else {
                        RestartMode::Wait
                    },
                },
                args.socket.as_deref().unwrap_or_else(|| config.socket()),
                serve::restart::answer_within(config.wait_minutes()),
            ),
            HostctlVerb::Rebuild(args) => (
                HostRequest::Rebuild {
                    from: serve::rebuild::FROM.to_owned(),
                },
                args.socket.as_deref().unwrap_or_else(|| config.socket()),
                serve::rebuild::answer_within(config.wait_minutes()),
            ),
            HostctlVerb::Host(args) => (
                HostRequest::Host {
                    from: HOST_FROM.to_owned(),
                },
                args.socket.as_deref().unwrap_or_else(|| config.socket()),
                HOST_ANSWER_TIMEOUT,
            ),
            HostctlVerb::Serve { .. } => return Ok(None),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(HostctlError::Runtime)?;
        runtime
            .block_on(notify::send_authenticated(socket, &request, Some(&token), out, within))
            .map(Some)
    };
    match run() {
        Ok(None) => None,
        Ok(Some(code)) => Some(Ok(code)),
        Err(error) => Some(Err(error)),
    }
}
