use std::fmt;

use serde::Serialize;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A problem on one particular server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerFailure {
    pub server: String,
    pub reason: String,
}

impl fmt::Display for ServerFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.server, self.reason)
    }
}

/// Why a single panel request failed. Never contains the API token.
#[derive(Debug, thiserror::Error)]
pub enum PanelError {
    #[error("unreachable: {0}")]
    Transport(String),
    #[error("API token rejected (HTTP 401)")]
    Unauthorized,
    #[error("API token lacks permission, an admin token is required (HTTP 403)")]
    Forbidden,
    #[error("API not found (HTTP 404): check the url and that the panel is v3.4.0 or newer")]
    NotFound,
    #[error("unexpected HTTP status {0}")]
    Status(u16),
    #[error("unexpected response: {0}")]
    Decode(String),
    #[error("panel refused the request: {0}")]
    Rejected(String),
    #[error("subscriptions are disabled on this panel")]
    SubscriptionsDisabled,
    #[error("panel reported an invalid subscription URL {0:?}")]
    InvalidSubUrl(String),
    #[error("no inbound that supports clients")]
    NoInbounds,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config: {0}")]
    Config(String),
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Server(ServerFailure),
    /// Preflight failed; nothing was written anywhere.
    #[error("servers unavailable, nothing was changed: {}", join(.0))]
    Unavailable(Vec<ServerFailure>),
    /// Clients found on these servers rule out the request; nothing was written.
    #[error("not possible, nothing was changed: {}", join(.0))]
    Conflict(Vec<ServerFailure>),
    /// Creation failed and was rolled back, except on the `not_cleaned` servers.
    #[error("client was not created: {}{}", join(.causes), leftovers(.not_cleaned))]
    AddFailed {
        causes: Vec<ServerFailure>,
        not_cleaned: Vec<ServerFailure>,
    },
}

fn join(failures: &[ServerFailure]) -> String {
    let parts: Vec<_> = failures.iter().map(ToString::to_string).collect();
    parts.join("; ")
}

fn leftovers(failures: &[ServerFailure]) -> String {
    if failures.is_empty() {
        String::new()
    } else {
        format!(" (rollback also failed: {})", join(failures))
    }
}
