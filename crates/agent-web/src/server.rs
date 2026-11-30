//! Read-only HTTP routes for the dashboard.

use axum::Router;

/// Builds the dashboard routes without opening or writing harness files.
pub fn router() -> Router {
    Router::new()
}

#[cfg(test)]
mod tests;
