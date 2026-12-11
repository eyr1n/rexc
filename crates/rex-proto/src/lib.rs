//! Client side of the Rex server protocol (API revision 31).
//!
//! The server documents the protocol itself at `GET /llms.txt`. In short:
//! one control WebSocket (`/api/control`, JSON) carries method calls and
//! events, and one data WebSocket per block (`/api/data`, binary) streams
//! that block's output.

pub mod apc;
pub mod control;
pub mod data;
pub mod transport;
pub mod types;
mod ws;

pub use control::{Control, Event};
pub use data::DataStream;
pub use transport::{Endpoint, Transport};

/// The newest control API revision this crate speaks.
pub const API_REVISION: u32 = 31;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("websocket: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("{code}: {message} (status {status})")]
    Api { code: String, message: String, status: u16 },
    #[error("ssh: {0}")]
    Ssh(String),
    #[error("data connection rejected: {0}")]
    DataRejected(data::RejectReason),
    #[error("connection closed")]
    Disconnected,
}

impl Error {
    /// The API error code, such as `not_found`, if the server returned one.
    pub fn api_code(&self) -> Option<&str> {
        match self {
            Error::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
