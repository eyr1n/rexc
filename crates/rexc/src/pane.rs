//! One task per visible block: keep a local terminal in step with the
//! block's data stream.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use ghostty_vt::Terminal;
use ghostty_vt::snapshot::{Scan, Scanner};
use rex_proto::apc::{RexMessage, Segment, Splitter};
use rex_proto::data::{DataStream, End, TERMINAL_SUBPROTOCOL};
use rex_proto::types::Ticket;
use rex_proto::{Control, Transport};
use serde_json::json;
use tokio::net::UnixStream;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

#[derive(Default)]
pub struct PaneState {
    /// None until the first snapshot arrives.
    pub term: Option<Terminal>,
    /// The program's exit code, once it has exited.
    pub exited: Option<i64>,
    /// Set when the stream can't be kept going; shown in the pane.
    pub error: Option<String>,
    /// The default colors Rex last sent for this terminal.
    pub theme: Option<RexMessage>,
}

pub struct Pane {
    pub state: Arc<Mutex<PaneState>>,
    task: JoinHandle<()>,
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Pane {
    pub fn spawn(
        control: Arc<Control>,
        transport: Arc<Transport>,
        session_id: String,
        block_id: String,
        redraw: Arc<Notify>,
    ) -> Self {
        let state = Arc::new(Mutex::new(PaneState::default()));
        let st = state.clone();
        let task = tokio::spawn(async move {
            let mut attempt = 0u32;
            loop {
                let started = Instant::now();
                match stream_once(&control, &transport, &session_id, &block_id, &st, &redraw).await {
                    Ok(()) => return,
                    Err(e) => {
                        tracing::debug!(%block_id, "pane stream: {e:#}");
                        if started.elapsed() > Duration::from_secs(10) {
                            attempt = 0;
                        }
                        attempt += 1;
                        if attempt > 5 {
                            st.lock().unwrap().error = Some(format!("{e:#}"));
                            redraw.notify_one();
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(200 * attempt as u64)).await;
                    }
                }
            }
        });
        Self { state, task }
    }
}

/// Run one stream from a fresh ticket until it ends. Returns Ok when the
/// stream is over for good (the block closed), Err when a new ticket might
/// help.
async fn stream_once(
    control: &Control,
    transport: &Transport,
    session_id: &str,
    block_id: &str,
    state: &Mutex<PaneState>,
    redraw: &Notify,
) -> Result<()> {
    let ticket: Ticket = control
        .call(
            "data.connect",
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "data_ref_id": "terminal",
                "subprotocol": TERMINAL_SUBPROTOCOL,
            }),
        )
        .await?;
    let mut data = DataStream::open(transport.stream().await?, TERMINAL_SUBPROTOCOL, &ticket.ticket).await?;

    let mut buf = Vec::new();
    let mut scanner = Scanner::new();
    let n = loop {
        buf.extend(next_or_resume(&mut data, transport).await?);
        match scanner.scan(&buf) {
            Scan::Incomplete => continue,
            Scan::Complete(n) => break n,
            Scan::Invalid(why) => bail!("not a terminal snapshot: {why}"),
        }
    };
    let (term, _) = Terminal::from_snapshot(&buf[..n]).map_err(|e| anyhow!("decoding snapshot: {e}"))?;
    {
        let mut st = state.lock().unwrap();
        st.term = Some(term);
        st.error = None;
    }

    let mut splitter = Splitter::new(data.nonce());
    let mut chunk = buf.split_off(n);
    loop {
        if !chunk.is_empty() {
            let segments = splitter.push(&chunk);
            let mut st = state.lock().unwrap();
            for seg in segments {
                match seg {
                    Segment::Output(bytes) => {
                        if let Some(t) = st.term.as_mut() {
                            t.write(&bytes);
                        }
                    }
                    Segment::Rex(RexMessage::Resize { cols, rows, cell_width_px, cell_height_px, .. }) => {
                        if let Some(t) = st.term.as_mut() {
                            let _ = t.resize(cols, rows, cell_width_px, cell_height_px);
                        }
                    }
                    Segment::Rex(RexMessage::ChildExited { exit_code }) => st.exited = Some(exit_code.unwrap_or(0)),
                    Segment::Rex(theme @ RexMessage::Theme { .. }) => st.theme = Some(theme),
                    Segment::Rex(_) => {}
                }
            }
            drop(st);
            redraw.notify_one();
        }
        chunk = match next_or_resume(&mut data, transport).await {
            Ok(c) => c,
            Err(e) if e.downcast_ref::<Closed>().is_some() => return Ok(()),
            Err(e) => return Err(e),
        };
    }
}

#[derive(Debug)]
struct Closed;
impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("block closed")
    }
}
impl std::error::Error for Closed {}

/// The next piece of the stream. If the connection drops, resume it on a new
/// connection, so the terminal continues without a new snapshot.
async fn next_or_resume(data: &mut DataStream<UnixStream>, transport: &Transport) -> Result<Vec<u8>> {
    loop {
        match data.next().await {
            Ok(chunk) => return Ok(chunk),
            Err(End::BlockClosed | End::Finished) => return Err(Closed.into()),
            Err(End::ReconnectRequired) => bail!("server asked for a new stream"),
            Err(End::Dropped(why)) => {
                tracing::debug!(?why, "data connection dropped; resuming");
                let deadline = Instant::now() + data.resume_window();
                let state = data.resume_state();
                let mut delay = Duration::from_millis(100);
                loop {
                    match async { DataStream::resume(transport.stream().await?, TERMINAL_SUBPROTOCOL, state).await }.await {
                        Ok(resumed) => {
                            *data = resumed;
                            break;
                        }
                        Err(rex_proto::Error::DataRejected(r)) => bail!("resume rejected: {r}"),
                        Err(e) if Instant::now() + delay < deadline => {
                            tracing::debug!("resume failed, retrying: {e}");
                            tokio::time::sleep(delay).await;
                            delay = (delay * 2).min(Duration::from_secs(2));
                        }
                        Err(e) => bail!("resume failed: {e}"),
                    }
                }
            }
        }
    }
}
