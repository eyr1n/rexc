//! The control connection: `GET /api/control`, subprotocol `rex.control.v1`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::{API_REVISION, Error, Result, ws};

pub const SUBPROTOCOL: &str = "rex.control.v1";

/// Who we are, sent in the hello. The whole hello must stay under 512 bytes.
#[derive(Debug, Clone, Serialize)]
pub struct ClientInfo {
    pub kind: &'static str,
    pub platform: &'static str,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl ClientInfo {
    pub fn new(kind: &'static str, name: impl Into<String>, version: impl Into<String>) -> Self {
        Self { kind, platform: "linux", name: name.into(), version: version.into(), label: None }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Welcome {
    pub protocol: String,
    pub limits: Limits,
    #[serde(default)]
    pub client: Option<WelcomeClient>,
    #[serde(default)]
    pub features: Option<Vec<String>>,
    #[serde(default)]
    pub api_revision: u32,
    #[serde(default)]
    pub api_server_revision: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Limits {
    pub max_message_bytes: usize,
}

#[derive(Clone, Deserialize)]
pub struct WelcomeClient {
    pub id: String,
    pub reconnect_token: String,
    #[serde(default)]
    pub resumed: bool,
}

// Never print the reconnect token.
impl std::fmt::Debug for WelcomeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WelcomeClient")
            .field("id", &self.id)
            .field("reconnect_token", &"<redacted>")
            .field("resumed", &self.resumed)
            .finish()
    }
}

/// An event from the server. `payload` is the inner `{"type", "payload"}`.
#[derive(Debug, Clone, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub payload: Value,
}

impl Event {
    /// The event's name, such as `session_created` or `session_event`.
    pub fn kind(&self) -> &str {
        self.payload.get("type").and_then(Value::as_str).unwrap_or("")
    }
}

#[derive(Debug, Deserialize)]
struct Response {
    id: String,
    seq: u64,
    #[serde(default)]
    payload: Option<Value>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    code: String,
    message: String,
    status: u16,
}

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Response>>>>;

/// A live control connection. Cheap to share behind an `Arc`.
pub struct Control {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next_id: AtomicU64,
    welcome: Welcome,
}

impl Control {
    /// Open the control WebSocket on `stream`, say hello, and wait for the
    /// welcome. Events arrive on the returned receiver, which closes when the
    /// connection does.
    pub async fn connect<S>(
        stream: S,
        client: ClientInfo,
        reconnect_token: Option<&str>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Event>)>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut ws = ws::open(stream, "/api/control", SUBPROTOCOL).await?;

        let mut hello = json!({
            "type": "hello",
            "api_revision": API_REVISION,
            "client": client,
        });
        if let Some(token) = reconnect_token {
            hello["reconnect_token"] = Value::String(token.to_owned());
        }
        let hello = hello.to_string();
        if hello.len() >= 512 {
            return Err(Error::Protocol(format!("hello is {} bytes, must be under 512", hello.len())));
        }
        ws.send(Message::text(hello)).await?;

        let welcome: Welcome = loop {
            let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await
                .map_err(|_| Error::Protocol("no welcome within 10s".into()))?
                .ok_or(Error::Disconnected)??;
            match msg {
                Message::Text(text) => break serde_json::from_str(&text).map_err(|e| Error::Protocol(format!("bad welcome: {e}")))?,
                Message::Close(frame) => return Err(Error::Protocol(format!("server closed before welcome: {frame:?}"))),
                _ => continue,
            }
        };
        if welcome.protocol != SUBPROTOCOL {
            return Err(Error::Protocol(format!("unexpected protocol {}", welcome.protocol)));
        }

        let (mut sink, mut source) = ws.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();

        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let closing = matches!(msg, Message::Close(_));
                if sink.send(msg).await.is_err() || closing {
                    break;
                }
            }
        });

        let reader_pending = pending.clone();
        tokio::spawn(async move {
            while let Some(Ok(msg)) = source.next().await {
                let Message::Text(text) = msg else {
                    if let Message::Close(frame) = msg {
                        tracing::debug!(?frame, "control connection closed by server");
                        break;
                    }
                    continue;
                };
                let value: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("unparseable control message: {e}");
                        continue;
                    }
                };
                match value.get("type").and_then(Value::as_str) {
                    Some("response") => match serde_json::from_value::<Response>(value) {
                        Ok(resp) => {
                            let waiter = reader_pending.lock().unwrap().remove(&resp.id);
                            if let Some(waiter) = waiter {
                                let _ = waiter.send(resp);
                            }
                        }
                        Err(e) => tracing::warn!("bad response: {e}"),
                    },
                    Some("event") => match serde_json::from_value::<Event>(value) {
                        Ok(ev) => {
                            let _ = event_tx.send(ev);
                        }
                        Err(e) => tracing::warn!("bad event: {e}"),
                    },
                    // A newer server may add message types; skip them.
                    _ => {}
                }
            }
            // Dropping the waiters makes every outstanding call fail with
            // Disconnected.
            reader_pending.lock().unwrap().clear();
        });

        Ok((Self { out: out_tx, pending, next_id: AtomicU64::new(1), welcome }, event_rx))
    }

    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Call a method and return its raw result.
    pub async fn call_value(&self, method: &str, payload: Value) -> Result<Value> {
        self.call_with_seq(method, payload).await.map(|(v, _)| v)
    }

    /// Call a method and return its result with the response's `seq`, for
    /// combining the result with events.
    pub async fn call_with_seq(&self, method: &str, payload: Value) -> Result<(Value, u64)> {
        self.start(method, payload)?.await
    }

    /// Send a request now and return a future for its result. Requests go
    /// out in the order `start` is called, which is what keeps ordered
    /// methods such as `client.key` in typing order even when their results
    /// are awaited elsewhere.
    pub fn start(
        &self,
        method: &str,
        payload: Value,
    ) -> Result<impl Future<Output = Result<(Value, u64)>> + Send + 'static> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let mut req = json!({"type": "request", "id": id, "method": method});
        if !payload.is_null() {
            req["payload"] = payload;
        }
        let text = req.to_string();
        if text.len() > self.welcome.limits.max_message_bytes {
            return Err(Error::Protocol(format!("{method} request is {} bytes, over the server limit", text.len())));
        }

        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        if self.out.send(Message::text(text)).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(Error::Disconnected);
        }
        Ok(async move {
            let resp = rx.await.map_err(|_| Error::Disconnected)?;
            if let Some(e) = resp.error {
                return Err(Error::Api { code: e.code, message: e.message, status: e.status });
            }
            Ok((resp.payload.unwrap_or(Value::Null), resp.seq))
        })
    }

    /// Call a method and deserialize its result.
    pub async fn call<T: DeserializeOwned>(&self, method: &str, payload: Value) -> Result<T> {
        let v = self.call_value(method, payload).await?;
        serde_json::from_value(v).map_err(|e| Error::Protocol(format!("{method}: unexpected result: {e}")))
    }

    /// Close the connection with a close frame. The server forgets the client
    /// at once, so this is a clean exit, not a detach that can be resumed.
    pub fn close(&self) {
        let _ = self.out.send(Message::Close(None));
    }
}
