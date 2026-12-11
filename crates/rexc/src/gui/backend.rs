//! The tokio side of the GUI: one connection to the server, attached to one
//! session. The GTK side sends `Cmd`s and receives `Ui` messages; pane
//! contents are shared through `Panes`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use rex_proto::control::ClientInfo;
use rex_proto::types::{Attached, Created, SessionList, View};
use rex_proto::{Control, Endpoint, Event, Transport};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use crate::pane::{Pane, PaneState};

pub const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";

/// Blocks on screen with their sizes in cells.
pub type Visible = Vec<(String, u16, u16)>;

/// Pane contents by block ID, read by the drawing code.
pub type Panes = Arc<Mutex<HashMap<String, Arc<Mutex<PaneState>>>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::Up => "up",
            Direction::Down => "down",
        }
    }
}

#[derive(Debug)]
pub enum Cmd {
    /// A `client.key` key object for the focused block.
    Key(Value),
    /// A key for a particular block, such as arrows from the wheel.
    KeyTo { block_id: String, key: Value },
    Paste { block_id: String, text: String },
    /// The blocks of `session_id` now on screen, their sizes in cells, and
    /// the size of a cell in pixels, which the server needs for mouse
    /// reports. Ignored if the window has moved on to another session.
    Visible { session_id: String, blocks: Visible, cell_px: (u16, u16) },
    /// Show another session, and in it `window_id` if given.
    SwitchSession { session_id: String, window_id: Option<String> },
    /// Create a session and show it.
    NewSession,
    /// Destroy a session and every program in it.
    DestroySession(String),
    /// A mouse or wheel event for a block (`block.event`).
    Event { block_id: String, event: Value },
    FocusBlock(String),
    FocusDirection(Direction),
    NextPane,
    PreviousPane,
    NewTab,
    /// `horizontal` puts the new pane on the right, `vertical` below.
    Split(&'static str),
    ClosePane,
    NextTab,
    PreviousTab,
    SelectTab(String),
    CloseWindow(String),
    MoveWindow { window_id: String, before: Option<String> },
    /// Set a window's label; empty restores the default.
    RenameWindow { window_id: String, label: String },
    Zoom,
}

impl Cmd {
    /// The block a command is addressed to, if it names one.
    fn block_id(&self) -> Option<&str> {
        match self {
            Cmd::KeyTo { block_id, .. } | Cmd::Paste { block_id, .. } | Cmd::Event { block_id, .. } | Cmd::FocusBlock(block_id) => {
                Some(block_id)
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum Ui {
    /// The shown session's view, whenever it changes.
    View(Box<View>),
    /// Every session with its windows, for the sidebar, and which one the
    /// window shows.
    Sessions { sessions: Vec<SessionEntry>, current: String },
    Redraw,
    /// A terminal's title, as its program set it, for a block of the shown
    /// session.
    Title { block_id: String, title: String },
    /// The name of the program in the foreground of a block of the shown
    /// session, such as zsh or claude; empty if none.
    Program { block_id: String, name: String },
    /// Something went wrong that the user should know about.
    Notice(String),
    /// The session is over or the connection is gone; the window should close.
    Ended(String),
}

/// A session as the sidebar lists it.
#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub session_id: String,
    pub label: String,
    /// Window IDs and labels, in tab order.
    pub windows: Vec<(String, String)>,
}

pub struct Options {
    pub endpoint: Endpoint,
    /// A session ID, label, or ID suffix. None attaches to the first session,
    /// or creates one if there are none.
    pub session: Option<String>,
}

pub async fn run(opts: Options, mut cmds: mpsc::UnboundedReceiver<Cmd>, ui: async_channel::Sender<Ui>, panes: Panes) {
    let mut link = Link::default();
    let reason = loop {
        match serve(&opts, &mut link, &mut cmds, &ui, &panes).await {
            Stop::Ended(reason) => break reason,
            // Never attached: the server, the SSH setup, or the session
            // name is wrong, and trying again won't help.
            Stop::Lost(why) if link.session_id.is_none() => break why,
            Stop::Lost(why) => {
                link.failures += 1;
                tracing::info!("connection lost ({why}); reconnecting, attempt {}", link.failures);
                if link.failures == 1 {
                    let _ = ui.send(Ui::Notice(format!("Connection lost ({why}). Reconnecting…"))).await;
                }
                // Back off 1, 2, 4, 8, then every 15 seconds. Keep the newest
                // layout while waiting; other input has nowhere to go.
                let delay = Duration::from_secs((1u64 << (link.failures - 1).min(4)).min(15));
                let wait = tokio::time::sleep(delay);
                tokio::pin!(wait);
                loop {
                    tokio::select! {
                        _ = &mut wait => break,
                        cmd = cmds.recv() => match cmd {
                            None => return,
                            Some(Cmd::Visible { session_id, blocks, cell_px }) if link.session_id.as_ref() == Some(&session_id) => {
                                link.visible = Some((blocks, cell_px))
                            }
                            Some(_) => {}
                        },
                    }
                }
            }
        }
    };
    let _ = ui.send(Ui::Ended(reason)).await;
}

/// What carries over from one connection to the next.
#[derive(Default)]
struct Link {
    /// The attached session, once there is one.
    session_id: Option<String>,
    /// Lets the server recognize this client when it comes back.
    token: Option<String>,
    /// The newest visible blocks, to claim and size again after a reconnect.
    visible: Option<(Visible, (u16, u16))>,
    /// Failed attempts since the last successful attach.
    failures: u32,
}

/// How a connection ended.
enum Stop {
    /// For good: the window closed or the session is gone.
    Ended(String),
    /// The connection failed or dropped; try again.
    Lost(String),
}

/// Connect, attach, and serve the window until the connection ends.
async fn serve(
    opts: &Options,
    link: &mut Link,
    cmds: &mut mpsc::UnboundedReceiver<Cmd>,
    ui: &async_channel::Sender<Ui>,
    panes: &Panes,
) -> Stop {
    match serve_inner(opts, link, cmds, ui, panes).await {
        Ok(stop) => stop,
        Err(e) => Stop::Lost(format!("{e:#}")),
    }
}

async fn serve_inner(
    opts: &Options,
    link: &mut Link,
    cmds: &mut mpsc::UnboundedReceiver<Cmd>,
    ui: &async_channel::Sender<Ui>,
    panes: &Panes,
) -> Result<Stop> {
    let transport = Arc::new(Transport::connect(&opts.endpoint).await.context("connecting")?);
    let client = ClientInfo::new("app", "rexc", env!("CARGO_PKG_VERSION"));
    // Offer the last token once; if the server turns it down, the next
    // attempt goes without.
    let token = link.token.take();
    let (control, mut events) = Control::connect(transport.stream().await?, client, token.as_deref()).await?;
    link.token = control.welcome().client.as_ref().map(|c| c.reconnect_token.clone());
    let control = Arc::new(control);

    // Follow every session for the sidebar.
    let mut dir = Directory::load(&control).await?;

    let mut current = match &link.session_id {
        Some(id) => id.clone(),
        None => match pick_session(&control, opts.session.as_deref()).await {
            Ok(id) => id,
            Err(e) => return Ok(Stop::Ended(format!("{e:#}"))),
        },
    };
    let mut reconnected = link.failures > 0;

    loop {
        let attached: Attached = match control.call("session.attach", json!({"session_id": current})).await {
            Ok(a) => a,
            Err(e) if e.api_code() == Some("session_not_found") || link.session_id.is_none() => {
                // Gone, or never reachable: show another session if there is one.
                dir.remove(&current);
                match dir.order.first() {
                    Some(other) if link.session_id.is_some() => {
                        current = other.clone();
                        continue;
                    }
                    _ if e.api_code() == Some("session_not_found") => return Ok(Stop::Ended("the session is gone".into())),
                    _ => return Ok(Stop::Ended(format!("attaching: {e}"))),
                }
            }
            Err(e) => return Err(e.into()),
        };
        if reconnected {
            let _ = ui.send(Ui::Notice("Reconnected".into())).await;
            reconnected = false;
        }
        link.session_id = Some(current.clone());
        link.failures = 0;
        dir.set_view(&current, attached.view);
        ui.send(Ui::View(Box::new(dir.views[&current].clone()))).await?;
        ui.send(dir.ui(&current)).await?;

        match serve_session(&control, &transport, &mut dir, &current, link, cmds, &mut events, ui, panes).await? {
            Next::Stop(stop) => return Ok(stop),
            Next::Switch(next) => {
                // Leave the old session running; its blocks pass to the next
                // client in line.
                let _ = control.call_value("session.detach", json!({"session_id": current})).await;
                panes.lock().unwrap().clear();
                link.visible = None;
                current = next;
            }
        }
    }
}

/// What to do after a session stops being shown.
enum Next {
    Stop(Stop),
    Switch(String),
}

/// Serve one attached session until the window switches away or the
/// connection ends.
#[allow(clippy::too_many_arguments)]
async fn serve_session(
    control: &Arc<Control>,
    transport: &Arc<Transport>,
    dir: &mut Directory,
    current: &str,
    link: &mut Link,
    cmds: &mut mpsc::UnboundedReceiver<Cmd>,
    events: &mut mpsc::UnboundedReceiver<Event>,
    ui: &async_channel::Sender<Ui>,
    panes: &Panes,
) -> Result<Next> {
    let redraw = Arc::new(Notify::new());
    let mut blocks = Blocks {
        control: control.clone(),
        transport: transport.clone(),
        session_id: current.to_owned(),
        redraw: redraw.clone(),
        panes: panes.clone(),
        live: HashMap::new(),
        owned: HashSet::new(),
        sizes: HashMap::new(),
    };
    let mut s = Session { control: control.clone(), session_id: current.to_owned(), ui: ui.clone() };
    // Blocks whose title has been asked for; title_changed keeps it current.
    let mut titled = HashSet::new();
    fetch_titles(control, current, &dir.views[current], &mut titled, ui);
    // After a reconnect, claim and size what the window shows again.
    if let Some((visible, cell_px)) = link.visible.clone() {
        blocks.show(&mut s, &visible, cell_px);
    }

    loop {
        tokio::select! {
            cmd = cmds.recv() => {
                let Some(cmd) = cmd else {
                    // The window closed: detach so the session keeps running.
                    let _ = control.call_value("session.detach", json!({"session_id": current})).await;
                    control.close();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return Ok(Next::Stop(Stop::Ended("window closed".into())));
                };
                match cmd {
                    Cmd::Visible { session_id, blocks: visible, cell_px } => {
                        // Sent before the window saw the switch: not ours.
                        if session_id == current {
                            blocks.show(&mut s, &visible, cell_px);
                            link.visible = Some((visible, cell_px));
                        }
                    }
                    Cmd::SwitchSession { session_id, window_id } => {
                        if let Some(window_id) = window_id {
                            s.fire("session.focus_window", json!({"session_id": session_id, "window_id": window_id}));
                        }
                        if session_id != current {
                            return Ok(Next::Switch(session_id));
                        }
                    }
                    Cmd::DestroySession(sid) => {
                        // The server wants the caller attached. For the
                        // shown session it is; the destroyed event then
                        // moves the window to another session.
                        if sid != current
                            && let Err(e) = control.call_value("session.attach", json!({"session_id": sid})).await
                        {
                            let _ = ui.send(Ui::Notice(format!("session.attach: {e}"))).await;
                            continue;
                        }
                        if let Err(e) = control.call_value("session.destroy", json!({"session_id": sid})).await {
                            let _ = ui.send(Ui::Notice(format!("session.destroy: {e}"))).await;
                            if sid != current {
                                let _ = control.call_value("session.detach", json!({"session_id": sid})).await;
                            }
                        }
                    }
                    Cmd::NewSession => {
                        let created: Result<Created, _> = control
                            .call("session.create", json!({"initial_windows": [{"layout": {"block": {"flavor": SHELL_FLAVOR}}}]}))
                            .await;
                        match created {
                            Ok(c) => return Ok(Next::Switch(c.session_id)),
                            Err(e) => {
                                let _ = ui.send(Ui::Notice(format!("session.create: {e}"))).await;
                            }
                        }
                    }
                    other => {
                        if let Some(view) = dir.views.get(current) {
                            // Input for a block of the session shown before
                            // a switch has nowhere to go.
                            let stale = other.block_id().is_some_and(|b| !view.blocks().any(|(_, i)| i.block_id == b));
                            if !stale {
                                s.command(other, view);
                            }
                        }
                    }
                }
            }
            ev = events.recv() => {
                let Some(ev) = ev else { return Ok(Next::Stop(Stop::Lost("disconnected from the server".into()))) };
                if let Some(("block_event", inner)) = session_event(&ev)
                    && ev.payload.get("payload").and_then(|p| p.get("session_id")).and_then(Value::as_str) == Some(current)
                    && let Some(block_id) = inner.get("block_id").and_then(Value::as_str)
                {
                    let payload = inner.get("payload").unwrap_or(&Value::Null);
                    let block_id = block_id.to_owned();
                    match inner.get("name").and_then(Value::as_str) {
                        Some("title_changed") => {
                            let title = payload.get("title").and_then(Value::as_str).unwrap_or_default().to_owned();
                            ui.send(Ui::Title { block_id, title }).await?;
                        }
                        Some("process_changed") => {
                            ui.send(Ui::Program { block_id, name: foreground_name(payload) }).await?;
                        }
                        _ => {}
                    }
                    continue;
                }
                match dir.apply(control, &ev).await? {
                    Change::None => {}
                    Change::Updated(sid) => {
                        if sid == current {
                            let view = &dir.views[current];
                            if view.windows.is_empty() {
                                // Nothing left to show here; go to another session.
                                match dir.order.iter().find(|o| o.as_str() != current) {
                                    Some(other) => return Ok(Next::Switch(other.clone())),
                                    None => return Ok(Next::Stop(Stop::Ended("the session has no windows left".into()))),
                                }
                            }
                            // Blocks that closed lose their claim and size.
                            let present: HashSet<String> = view.blocks().map(|(_, b)| b.block_id.clone()).collect();
                            blocks.owned.retain(|b| present.contains(b));
                            blocks.sizes.retain(|b, _| present.contains(b));
                            titled.retain(|b| present.contains(b));
                            fetch_titles(control, current, view, &mut titled, ui);
                            ui.send(Ui::View(Box::new(view.clone()))).await?;
                        }
                        ui.send(dir.ui(current)).await?;
                    }
                    Change::Destroyed(sid) => {
                        if sid == current {
                            let _ = ui.send(Ui::Notice("The session was destroyed".into())).await;
                            match dir.order.first() {
                                Some(other) => return Ok(Next::Switch(other.clone())),
                                None => return Ok(Next::Stop(Stop::Ended("the session was destroyed".into()))),
                            }
                        }
                        ui.send(dir.ui(current)).await?;
                    }
                }
            }
            _ = redraw.notified() => {
                let _ = ui.try_send(Ui::Redraw);
            }
        }
    }
}

/// Every session on the server and its latest view, kept current from the
/// events `session.attach_all` sends.
struct Directory {
    order: Vec<String>,
    views: HashMap<String, View>,
}

enum Change {
    None,
    Updated(String),
    Destroyed(String),
}

impl Directory {
    async fn load(control: &Control) -> Result<Self> {
        let all: SessionList = control.call("session.attach_all", json!({"event_scope": "session"})).await?;
        let mut dir = Directory { order: Vec::new(), views: HashMap::new() };
        for s in all.sessions {
            match control.call::<View>("session.view", json!({"session_id": s.session_id})).await {
                Ok(view) => {
                    dir.order.push(s.session_id.clone());
                    dir.views.insert(s.session_id, view);
                }
                // Destroyed since the list was taken.
                Err(e) if e.api_code() == Some("session_not_found") => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(dir)
    }

    fn set_view(&mut self, sid: &str, view: View) {
        if !self.order.iter().any(|o| o == sid) {
            self.order.push(sid.to_owned());
        }
        if self.views.get(sid).is_none_or(|v| v.revision <= view.revision) {
            self.views.insert(sid.to_owned(), view);
        }
    }

    fn remove(&mut self, sid: &str) {
        self.order.retain(|o| o != sid);
        self.views.remove(sid);
    }

    async fn refresh(&mut self, control: &Control, sid: &str) -> Result<Change> {
        match control.call::<View>("session.view", json!({"session_id": sid})).await {
            Ok(view) => {
                self.set_view(sid, view);
                Ok(Change::Updated(sid.to_owned()))
            }
            Err(e) if e.api_code() == Some("session_not_found") => {
                self.remove(sid);
                Ok(Change::Destroyed(sid.to_owned()))
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn apply(&mut self, control: &Control, ev: &Event) -> Result<Change> {
        let p = ev.payload.get("payload").unwrap_or(&Value::Null);
        let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        match ev.kind() {
            "session_created" => match p.get("session").and_then(|s| str_of(s, "session_id")) {
                Some(sid) => self.refresh(control, &sid).await,
                None => Ok(Change::None),
            },
            "session_destroyed" => match str_of(p, "session_id") {
                Some(sid) => {
                    self.remove(&sid);
                    Ok(Change::Destroyed(sid))
                }
                None => Ok(Change::None),
            },
            "session_moved" => {
                let Some(sid) = str_of(p, "session_id") else { return Ok(Change::None) };
                self.order.retain(|o| *o != sid);
                let at = str_of(p, "before_session_id").and_then(|b| self.order.iter().position(|o| *o == b));
                self.order.insert(at.unwrap_or(self.order.len()), sid.clone());
                Ok(Change::Updated(sid))
            }
            "session_event" => {
                let Some(sid) = str_of(p, "session_id") else { return Ok(Change::None) };
                let Some((kind, inner)) = session_event(ev) else { return Ok(Change::None) };
                match kind {
                    "session_view_changed" => {
                        let rev = inner.get("revision").and_then(Value::as_u64).unwrap_or(u64::MAX);
                        if self.views.get(&sid).is_some_and(|v| v.revision >= rev) {
                            return Ok(Change::None);
                        }
                        self.refresh(control, &sid).await
                    }
                    "session_label_changed" => self.refresh(control, &sid).await,
                    "session_destroyed" => {
                        self.remove(&sid);
                        Ok(Change::Destroyed(sid))
                    }
                    _ => Ok(Change::None),
                }
            }
            _ => Ok(Change::None),
        }
    }

    fn ui(&self, current: &str) -> Ui {
        let sessions = self
            .order
            .iter()
            .filter_map(|sid| self.views.get(sid).map(|v| (sid, v)))
            .map(|(sid, v)| SessionEntry {
                session_id: sid.clone(),
                label: v.label.clone(),
                windows: v.windows.iter().map(|w| (w.window_id.clone(), w.label.clone())).collect(),
            })
            .collect();
        Ui::Sessions { sessions, current: current.to_owned() }
    }
}

/// The blocks on screen: their streams, and which we claimed and sized.
struct Blocks {
    control: Arc<Control>,
    transport: Arc<Transport>,
    session_id: String,
    redraw: Arc<Notify>,
    panes: Panes,
    live: HashMap<String, Pane>,
    owned: HashSet<String>,
    sizes: HashMap<String, (u16, u16, u16, u16)>,
}

impl Blocks {
    /// Stream, claim, and size the blocks now visible; drop the rest.
    fn show(&mut self, s: &mut Session, visible: &[(String, u16, u16)], cell_px: (u16, u16)) {
        let want: HashSet<&String> = visible.iter().map(|(b, _, _)| b).collect();
        self.live.retain(|b, _| want.contains(b));
        self.panes.lock().unwrap().retain(|b, _| want.contains(b));
        let sid = &self.session_id;
        let mut claim = Vec::new();
        for (block, _, _) in visible {
            if !self.live.contains_key(block) {
                let pane = Pane::spawn(self.control.clone(), self.transport.clone(), sid.clone(), block.clone(), self.redraw.clone());
                self.panes.lock().unwrap().insert(block.clone(), pane.state.clone());
                self.live.insert(block.clone(), pane);
            }
            if self.owned.insert(block.clone()) {
                claim.push(block.clone());
            }
        }
        // Claim first, so the theme and size apply at once. While we own a
        // block it shows our colors; another client that takes it back
        // brings its own.
        if !claim.is_empty() {
            s.fire("session.own_block", json!({"session_id": sid, "block_ids": claim, "mode": "take"}));
            for block in &claim {
                s.fire("com.superlogical.terminal.set_theme", json!({
                    "session_id": sid, "block_id": block, "args": theme(),
                }));
            }
        }
        for (block, cols, rows) in visible {
            let size = (*cols, *rows, cell_px.0, cell_px.1);
            if *cols > 0 && *rows > 0 && self.sizes.get(block) != Some(&size) {
                self.sizes.insert(block.clone(), size);
                s.fire("com.superlogical.terminal.resize", json!({
                    "session_id": sid, "block_id": block,
                    "args": {"columns": cols, "rows": rows,
                             "cell_width_px": cell_px.0.max(1), "cell_height_px": cell_px.1.max(1)},
                }));
            }
        }
    }
}

/// The colors this client shows terminals in: Ghostty's defaults, dark.
fn theme() -> Value {
    let hex = |(r, g, b): ghostty_vt::render::Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    json!({
        "foreground": hex(super::paint::DEFAULT_FG),
        "background": hex(super::paint::DEFAULT_BG),
        "cursor": hex(super::paint::DEFAULT_FG),
        "scheme": "dark",
    })
}

struct Session {
    control: Arc<Control>,
    session_id: String,
    ui: async_channel::Sender<Ui>,
}

impl Session {
    /// Send a request now, in order with every other request, and report a
    /// failure without waiting for it here.
    fn fire(&mut self, method: &str, payload: Value) {
        let method = method.to_owned();
        let ui = self.ui.clone();
        match self.control.start(&method, payload) {
            Ok(fut) => {
                tokio::spawn(async move {
                    if let Err(e) = fut.await {
                        tracing::warn!("{method}: {e}");
                        let _ = ui.send(Ui::Notice(format!("{method}: {e}"))).await;
                    }
                });
            }
            Err(e) => {
                let _ = self.ui.try_send(Ui::Notice(format!("{method}: {e}")));
            }
        }
    }

    fn command(&mut self, cmd: Cmd, view: &View) {
        let sid = self.session_id.clone();
        let shell = json!({"block": {"flavor": SHELL_FLAVOR}});
        match cmd {
            Cmd::Key(key) => self.fire("client.key", json!({"session_id": sid, "key": key})),
            Cmd::KeyTo { block_id, key } => {
                self.fire("client.key", json!({"session_id": sid, "block_id": block_id, "key": key}))
            }
            Cmd::Paste { block_id, text } => self.fire(
                "block.event",
                json!({"session_id": sid, "block_id": block_id, "event": {"type": "paste", "payload": {"text": text}}}),
            ),
            Cmd::FocusBlock(block_id) => self.fire("session.focus_block", json!({"session_id": sid, "block_id": block_id})),
            Cmd::FocusDirection(d) => {
                self.fire("session.focus_direction", json!({"session_id": sid, "direction": d.as_str()}))
            }
            Cmd::NextPane => self.fire("session.focus_next_pane", json!({"session_id": sid, "wrap": true})),
            Cmd::PreviousPane => self.fire("session.focus_previous_pane", json!({"session_id": sid, "wrap": true})),
            Cmd::NewTab => self.fire("session.new_window", json!({"session_id": sid, "layout": shell, "focus": true})),
            Cmd::Split(direction) => self.fire(
                "session.new_split",
                json!({"session_id": sid, "direction": direction, "side": "after", "layout": shell, "focus": true}),
            ),
            Cmd::ClosePane => {
                let focused = view
                    .windows
                    .iter()
                    .find(|w| Some(&w.window_id) == view.active_window_id.as_ref())
                    .and_then(|w| w.focused_block_id.clone());
                if let Some(block_id) = focused {
                    self.fire("block.close", json!({"session_id": sid, "block_id": block_id, "undoable": true}));
                }
            }
            Cmd::NextTab => self.fire("session.focus_next_window", json!({"session_id": sid, "wrap": true})),
            Cmd::PreviousTab => self.fire("session.focus_previous_window", json!({"session_id": sid, "wrap": true})),
            Cmd::SelectTab(window_id) => self.fire("session.focus_window", json!({"session_id": sid, "window_id": window_id})),
            Cmd::CloseWindow(window_id) => {
                self.fire("session.close_window", json!({"session_id": sid, "window_id": window_id, "undoable": true}))
            }
            Cmd::MoveWindow { window_id, before } => {
                let mut args = json!({"session_id": sid, "window_id": window_id});
                if let Some(before) = before {
                    args["before_window_id"] = json!(before);
                }
                self.fire("session.move_window", args)
            }
            Cmd::RenameWindow { window_id, label } => self.fire(
                "session.set_window_label",
                json!({"session_id": sid, "window_id": window_id, "label": label}),
            ),
            Cmd::Zoom => self.fire("session.zoom_block", json!({"session_id": sid})),
            Cmd::Event { block_id, event } => {
                self.fire("block.event", json!({"session_id": sid, "block_id": block_id, "event": event}))
            }
            Cmd::Visible { .. } | Cmd::SwitchSession { .. } | Cmd::NewSession | Cmd::DestroySession(_) => {
                unreachable!("handled by the loop")
            }
        }
    }
}

/// Ask for the title and foreground program of each block in `view` not
/// asked about yet; title_changed and process_changed keep them current.
/// Blocks that aren't terminals have neither method; their errors are
/// dropped.
fn fetch_titles(control: &Arc<Control>, session_id: &str, view: &View, titled: &mut HashSet<String>, ui: &async_channel::Sender<Ui>) {
    for (_, b) in view.blocks() {
        if !titled.insert(b.block_id.clone()) {
            continue;
        }
        let args = json!({"session_id": session_id, "block_id": b.block_id, "args": {}});
        for method in ["com.superlogical.terminal.title", "com.superlogical.terminal.process"] {
            let Ok(fut) = control.start(method, args.clone()) else { continue };
            let (ui, block_id) = (ui.clone(), b.block_id.clone());
            tokio::spawn(async move {
                let Ok((v, _)) = fut.await else { return };
                let msg = match v.get("title").and_then(Value::as_str) {
                    Some(title) => Ui::Title { block_id, title: title.to_owned() },
                    None => Ui::Program { block_id, name: foreground_name(&v) },
                };
                let _ = ui.send(msg).await;
            });
        }
    }
}

/// The foreground process's name from a `process` result or a
/// `process_changed` event; empty when there is none.
fn foreground_name(v: &Value) -> String {
    v.pointer("/foreground/name").and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// For a `session_event`, its inner event's name and fields.
fn session_event(ev: &Event) -> Option<(&str, &Value)> {
    if ev.kind() != "session_event" {
        return None;
    }
    let inner = ev.payload.get("payload")?.get("event")?;
    Some((inner.get("type")?.as_str()?, inner.get("payload").unwrap_or(&Value::Null)))
}

async fn pick_session(control: &Control, target: Option<&str>) -> Result<String> {
    if let Some(target) = target {
        return Ok(crate::resolve_session(control, target).await?.session_id);
    }
    let list: SessionList = control.call("session.list", json!({})).await?;
    if let Some(first) = list.sessions.first() {
        return Ok(first.session_id.clone());
    }
    let created: Created = control
        .call("session.create", json!({"initial_windows": [{"layout": {"block": {"flavor": SHELL_FLAVOR}}}]}))
        .await?;
    Ok(created.session_id)
}
