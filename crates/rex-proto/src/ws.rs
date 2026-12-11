use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::{Error, Result};

/// Open a WebSocket on an already-connected byte stream.
///
/// Over a Unix socket any host name works, so the URL is only used for its
/// path. Compression is never negotiated: the control protocol requires the
/// hello to go out uncompressed, and data connections are never compressed.
pub(crate) async fn open<S>(stream: S, path: &str, subprotocol: &str) -> Result<WebSocketStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut req = format!("ws://localhost{path}").into_client_request()?;
    req.headers_mut()
        .insert("Sec-WebSocket-Protocol", HeaderValue::from_str(subprotocol).expect("valid header"));
    let config = WebSocketConfig::default().max_message_size(Some(16 << 20));
    let (ws, resp) = tokio_tungstenite::client_async_with_config(req, stream, Some(config)).await?;
    let agreed = resp.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok());
    if agreed != Some(subprotocol) {
        return Err(Error::Protocol(format!("server did not agree to subprotocol {subprotocol} (got {agreed:?})")));
    }
    Ok(ws)
}
