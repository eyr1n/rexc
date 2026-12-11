mod config;
mod gui;
mod layout;
mod pane;

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use ghostty_vt::Terminal;
use ghostty_vt::snapshot::{Scan, Scanner};
use rex_proto::apc::{RexMessage, Segment, Splitter};
use rex_proto::control::ClientInfo;
use rex_proto::data::{DataStream, TERMINAL_SUBPROTOCOL};
use rex_proto::types::{Attached, Created, SessionList, SessionSummary, Ticket};
use rex_proto::{Control, Transport};
use serde_json::json;

/// A Ghostty-style client for remote Rex servers. With no command, opens a
/// window attached to a session.
///
/// The host is set in ~/.config/rexc/config ($XDG_CONFIG_HOME/rexc/config):
///
///     host = HOST    # an SSH destination, or unix:///path
#[derive(Parser)]
#[command(name = "rexc", bin_name = "rexc", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open a window attached to a session (the default).
    Open {
        /// Session ID, label, or ID suffix. Defaults to the first session,
        /// or a new one if there are none.
        session: Option<String>,
    },
    /// List sessions.
    #[command(alias = "list")]
    Ls,
    /// Create a session with one shell.
    New {
        /// The session's label.
        #[arg(short = 'l', long)]
        label: Option<String>,
    },
    /// Destroy a session and everything in it.
    Kill {
        /// Session ID, label, or ID suffix (4+ characters).
        session: String,
    },
    /// Print the focused terminal of a session, restored from its live stream.
    Capture {
        /// Session ID, label, or ID suffix (4+ characters).
        session: String,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_env("REXC_LOG")).with_writer(std::io::stderr).init();
    let cli = Cli::parse();
    let (config, path) = config::Config::load()?;
    let endpoint = config.endpoint(&path)?;
    let rt = tokio::runtime::Runtime::new()?;

    let command = cli.command.unwrap_or(Command::Open { session: None });
    if let Command::Open { session } = command {
        return gui::run(&rt, gui::Options { endpoint, session });
    }

    rt.block_on(async {
        let transport = Transport::connect(&endpoint).await.context("connecting")?;
        let client = ClientInfo::new("cli", "rexc", env!("CARGO_PKG_VERSION"));
        let (control, _events) = Control::connect(transport.stream().await?, client, None).await?;
        let result = run(&control, &transport, command).await;
        control.close();
        // Give the close frame a moment to leave before the tunnel goes down.
        tokio::time::sleep(Duration::from_millis(50)).await;
        result
    })
}

async fn run(control: &Control, transport: &Transport, command: Command) -> Result<()> {
    match command {
        Command::Open { .. } => unreachable!("handled in main"),
        Command::Ls => {
            let list: SessionList = control.call("session.list", json!({})).await?;
            for s in list.sessions {
                println!("{}\t{}", short_id(&s.session_id), s.label);
            }
        }
        Command::New { label } => {
            let mut args = json!({
                "initial_windows": [{"layout": {"block": {"flavor": "com.superlogical.terminal.shell"}}}],
            });
            if let Some(label) = label {
                args["label"] = json!(label);
            }
            let created: Created = control.call("session.create", args).await?;
            println!("{}", created.session_id);
        }
        Command::Kill { session } => {
            let s = resolve_session(control, &session).await?;
            // The server only lets a connection act on sessions it is attached to.
            control.call_value("session.attach", json!({"session_id": s.session_id})).await?;
            control.call_value("session.destroy", json!({"session_id": s.session_id})).await?;
            println!("destroyed {} {}", short_id(&s.session_id), s.label);
        }
        Command::Capture { session } => {
            let s = resolve_session(control, &session).await?;
            let text = capture(control, transport, &s.session_id).await?;
            print!("{text}");
        }
    }
    Ok(())
}

/// Find a session the way `rex` targets do: full ID, case-insensitive label,
/// then an ID suffix of at least four characters.
async fn resolve_session(control: &Control, target: &str) -> Result<SessionSummary> {
    let list: SessionList = control.call("session.list", json!({})).await?;
    let by = |f: &dyn Fn(&SessionSummary) -> bool| list.sessions.iter().filter(|s| f(s)).cloned().collect::<Vec<_>>();
    let mut found = by(&|s| s.session_id == target);
    if found.is_empty() {
        found = by(&|s| s.label.eq_ignore_ascii_case(target));
    }
    if found.is_empty() && target.len() >= 4 {
        found = by(&|s| s.session_id.ends_with(target));
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!("no session matches {target:?}"),
        n => bail!("{target:?} matches {n} sessions"),
    }
}

/// Attach, open the focused block's terminal stream, restore it with
/// libghostty-vt, and return the screen and scrollback as text.
async fn capture(control: &Control, transport: &Transport, session_id: &str) -> Result<String> {
    let attached: Attached = control.call("session.attach", json!({"session_id": session_id})).await?;
    let view = attached.view;
    let window = view
        .windows
        .iter()
        .find(|w| Some(&w.window_id) == view.active_window_id.as_ref())
        .or(view.windows.first())
        .ok_or_else(|| anyhow!("session has no windows"))?;
    let block_id = window
        .focused_block_id
        .clone()
        .or_else(|| view.blocks().next().map(|(_, b)| b.block_id.clone()))
        .ok_or_else(|| anyhow!("session has no blocks"))?;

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

    // The snapshot comes first, possibly over many messages.
    let mut buf = Vec::new();
    let mut scanner = Scanner::new();
    let snapshot_len = loop {
        let chunk = data.next().await.map_err(|e| anyhow!("stream ended during snapshot: {e:?}"))?;
        buf.extend_from_slice(&chunk);
        match scanner.scan(&buf) {
            Scan::Incomplete => continue,
            Scan::Complete(n) => break n,
            Scan::Invalid(why) => bail!("terminal stream does not start with a snapshot: {why}"),
        }
    };
    let (mut term, _) = Terminal::from_snapshot(&buf[..snapshot_len]).map_err(|e| anyhow!("decoding snapshot: {e}"))?;

    // Apply what follows until the stream goes quiet.
    let mut splitter = Splitter::new(data.nonce());
    let mut pending = buf.split_off(snapshot_len);
    loop {
        for seg in splitter.push(&pending) {
            match seg {
                Segment::Output(bytes) => term.write(&bytes),
                Segment::Rex(RexMessage::Resize { cols, rows, cell_width_px, cell_height_px, .. }) => {
                    term.resize(cols, rows, cell_width_px, cell_height_px).map_err(|e| anyhow!("resize: {e}"))?;
                }
                Segment::Rex(other) => tracing::debug!(?other, "rex message"),
            }
        }
        match tokio::time::timeout(Duration::from_millis(300), data.next()).await {
            Ok(Ok(chunk)) => pending = chunk,
            Ok(Err(end)) => {
                tracing::debug!(?end, "stream ended");
                break;
            }
            Err(_) => break,
        }
    }
    data.finish().await;
    control.call_value("session.detach", json!({"session_id": session_id})).await?;
    term.plain_text().map_err(|e| anyhow!("formatting: {e}"))
}

fn short_id(id: &str) -> &str {
    let tail = id.rsplit('-').next().unwrap_or(id);
    if tail.len() >= 8 { &tail[tail.len() - 8..] } else { id }
}
