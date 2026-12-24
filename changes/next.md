### New features
- [agent] `agent hostctl serve --config hostctl.toml` runs the host service on a private unix socket: it answers `status` requests with the daemon's report, serves one request at a time and refuses the next while one runs, and records every request in `hostctl.log` beside the socket.
