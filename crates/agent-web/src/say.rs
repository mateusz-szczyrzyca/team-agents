//! The write form of the Supervisors' room: `POST /supervisor/say` sends what the human typed on
//! the page to the daemon's control socket, with the owner's control token, and the daemon keeps a
//! room entry written by its signed-in Tailscale login.

use axum::http::StatusCode;
use axum::response::IntoResponse;

/// The materialized body limit of the form, the design's 16 KiB. (Wired to the route in this
/// item's GREEN commit.)
#[expect(dead_code, reason = "wired to the route in the GREEN commit of this item")]
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;

/// The stub of the write route: it answers every request the same way until this item's next commit
/// implements it.
pub(crate) async fn post() -> axum::response::Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        "the supervisors' write form is not in this build",
    )
        .into_response()
}
