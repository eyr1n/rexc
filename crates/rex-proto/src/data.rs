//! Data connections: `GET /api/data`, one per block stream.
//!
//! Handshake messages are fixed binary layouts, integers little-endian:
//! HELLO `0x01 ticket[16]`, RESUME `0x02 token[16] received:u64`,
//! WELCOME `0x81 token[16] 0 0 0 hold_ms:u32 nonce:u64`, REJECT `0x82 reason`.

use std::fmt;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::{Error, Result, ws};

pub const TERMINAL_SUBPROTOCOL: &str = "rex.data.terminal.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    BadTicket,
    AlreadyConnected,
    Unavailable,
    LimitReached,
    Malformed,
    ServerFailed,
    WrongSubprotocol,
    Unknown(u8),
}

impl From<u8> for RejectReason {
    fn from(b: u8) -> Self {
        match b {
            1 => Self::BadTicket,
            2 => Self::AlreadyConnected,
            3 => Self::Unavailable,
            4 => Self::LimitReached,
            5 => Self::Malformed,
            6 => Self::ServerFailed,
            7 => Self::WrongSubprotocol,
            other => Self::Unknown(other),
        }
    }
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Why a data stream stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The stream ended normally (1000).
    Finished,
    /// The block closed (4000). Don't reconnect.
    BlockClosed,
    /// Start a new stream with a new ticket (1013).
    ReconnectRequired,
    /// The connection dropped or closed with another code; a resume may work.
    Dropped(Option<String>),
}

/// The state needed to resume a stream on a new connection.
#[derive(Clone, Copy)]
pub struct ResumeState {
    pub token: [u8; 16],
    pub received: u64,
}

pub struct DataStream<S> {
    ws: WebSocketStream<S>,
    token: [u8; 16],
    nonce: u64,
    hold: Duration,
    received: u64,
}

impl<S> DataStream<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Open a new stream with a ticket from `data.connect`.
    pub async fn open(stream: S, subprotocol: &str, ticket: &str) -> Result<Self> {
        let ticket = URL_SAFE_NO_PAD
            .decode(ticket.trim_end_matches('='))
            .map_err(|e| Error::Protocol(format!("bad ticket: {e}")))?;
        if ticket.len() != 16 {
            return Err(Error::Protocol(format!("ticket is {} bytes, expected 16", ticket.len())));
        }
        let mut hello = Vec::with_capacity(17);
        hello.push(0x01);
        hello.extend_from_slice(&ticket);
        Self::handshake(stream, subprotocol, hello, 0).await
    }

    /// Continue a dropped stream from the first byte not yet received.
    pub async fn resume(stream: S, subprotocol: &str, state: ResumeState) -> Result<Self> {
        let mut msg = Vec::with_capacity(25);
        msg.push(0x02);
        msg.extend_from_slice(&state.token);
        msg.extend_from_slice(&state.received.to_le_bytes());
        Self::handshake(stream, subprotocol, msg, state.received).await
    }

    async fn handshake(stream: S, subprotocol: &str, first: Vec<u8>, received: u64) -> Result<Self> {
        let mut ws = ws::open(stream, "/api/data", subprotocol).await?;
        ws.send(Message::binary(first)).await?;
        let reply = loop {
            let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await
                .map_err(|_| Error::Protocol("no data WELCOME within 10s".into()))?
                .ok_or(Error::Disconnected)??;
            match msg {
                Message::Binary(b) => break b,
                Message::Close(frame) => return Err(Error::Protocol(format!("data connection closed during handshake: {frame:?}"))),
                _ => continue,
            }
        };
        match reply.first() {
            Some(0x81) if reply.len() == 32 => {
                let token: [u8; 16] = reply[1..17].try_into().unwrap();
                let hold_ms = u32::from_le_bytes(reply[20..24].try_into().unwrap());
                let nonce = u64::from_le_bytes(reply[24..32].try_into().unwrap());
                Ok(Self { ws, token, nonce, hold: Duration::from_millis(hold_ms.into()), received })
            }
            Some(0x82) if reply.len() >= 2 => Err(Error::DataRejected(reply[1].into())),
            _ => Err(Error::Protocol(format!("unexpected data handshake reply ({} bytes)", reply.len()))),
        }
    }

    /// The channel nonce that marks Rex's own APC messages in a terminal stream.
    pub fn nonce(&self) -> u64 {
        self.nonce
    }

    /// How long the server keeps a dropped stream for a resume.
    pub fn resume_window(&self) -> Duration {
        self.hold
    }

    pub fn resume_state(&self) -> ResumeState {
        ResumeState { token: self.token, received: self.received }
    }

    /// The next piece of the stream. Piece boundaries carry no meaning.
    /// Every returned byte counts as received for a later resume, so hand
    /// all of it to the consumer.
    pub async fn next(&mut self) -> Result<Vec<u8>, End> {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Binary(b))) => {
                    self.received += b.len() as u64;
                    return Ok(b.into());
                }
                Some(Ok(Message::Close(frame))) => return Err(end_from_close(frame)),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(End::Dropped(Some(e.to_string()))),
                None => return Err(End::Dropped(None)),
            }
        }
    }

    /// End the stream for good (close code 1000).
    pub async fn finish(mut self) {
        let _ = self.ws.close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })).await;
    }
}

fn end_from_close(frame: Option<CloseFrame>) -> End {
    let Some(frame) = frame else { return End::Dropped(None) };
    match u16::from(frame.code) {
        1000 => End::Finished,
        4000 => End::BlockClosed,
        1013 => End::ReconnectRequired,
        code => End::Dropped(Some(format!("{code} {}", frame.reason))),
    }
}
